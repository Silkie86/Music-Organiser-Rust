//! The Settings page (spec 3.9, folded from the C# app's nine tabs to five, 3A): General (the look, the size of
//! everything, the start page, the pace, the sound output, and About with the "Made with Slint" credit), Folders (where
//! your projects, samples, MIDI and moved plugin data are, and where exports go), DAWs, Shortcuts and Developer. A
//! page's own numbers live in an Options popover on that page, not here.
//!
//! Every word the page shows is decided here, so it's tested without a window. The choices are kept by
//! [`crate::app_settings`]: this app's own file over the C# app's, which stays read-only.

use std::path::{Path, PathBuf};

use mo_dawlink::scripts::{BitwigInstalled, Installed, ScriptState};

use mo_space::folder_move::MovedFolder;

use chrono::{NaiveDate, NaiveDateTime};

use crate::background::Pace;
use crate::backup::thousands;
use crate::places::{LAST_PAGE_CHOICE, Place};
use crate::shell::{self, Os};
use crate::sound_scan::ScanState;
use crate::themes::{ACCENTS, FONTS, SIZES, THEMES, Theme, font_named, parse_hex, size_from_setting};
use mo_library::folders::FolderList;

/// The page's tabs, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    General,
    Folders,
    Daws,
    Shortcuts,
    Developer,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::General, Tab::Folders, Tab::Daws, Tab::Shortcuts, Tab::Developer];

    pub fn name(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Folders => "Folders",
            Tab::Daws => "DAWs",
            Tab::Shortcuts => "Shortcuts",
            Tab::Developer => "Developer",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Option<Tab> {
        Tab::ALL.get(i).copied()
    }

    /// The tab Settings opens on, from the `settings_tab` setting (the last one used, as in the C# app). The C# app's
    /// tabs fold into these: Appearance and Performance were General's, Projects, Sounds and Plugins held their
    /// folders, DAW links is DAWs, and anything else opens General.
    pub fn from_setting(value: Option<&str>) -> Tab {
        match value.unwrap_or_default() {
            "Folders" | "Projects" | "Sounds" | "Plugins" | "MIDI" => Tab::Folders,
            "DAWs" | "DAW links" => Tab::Daws,
            "Shortcuts" => Tab::Shortcuts,
            "Developer" => Tab::Developer,
            _ => Tab::General,
        }
    }

    /// What the tab is for, under the page's title.
    pub fn summary(self) -> &'static str {
        match self {
            Tab::General => "How the app looks and behaves everywhere",
            Tab::Folders => "Where your projects, samples, MIDI and plugin data are, and where exports go",
            Tab::Daws => "The links that let the app talk to Bitwig and FL Studio",
            Tab::Shortcuts => "Every key, in one list",
            Tab::Developer => "The app's version, its logs and its own files, for testing at home",
        }
    }
}

/// What the Background helper card says it is: on Windows it starts at login and shows by the clock; elsewhere the
/// app starts it and there's no icon yet.
pub fn helper_intro(windows: bool) -> &'static str {
    if windows {
        "A small part of the app that starts when you log in to Windows and stays by the clock as a dot (green when \
         Bitwig is connected). For now that's all it does: later it will keep the live link to Bitwig, so the plugins \
         can use it with the app closed and the app has less to do when it opens. It's built to stay light: no window, no lists in memory, low priority. \
         Right-click the dot to pause or quit it. Turning this off quits it and takes it out of Windows' startup list."
    } else {
        "A small part of the app that keeps running after the app closes. For now it only watches whether Bitwig is \
         connected: later it will keep the live link to Bitwig, so the plugins can use it with the app closed and \
         the app has less to do when it opens. It's built to stay light: \
         no window, no lists in memory, low priority. The app starts it each time it opens (starting at login and \
         its icon are only on Windows for now). Turning this off quits it."
    }
}

/// One theme to pick, drawn as a little picture of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeCard {
    pub name: &'static str,
    pub description: &'static str,
    /// Its colours, 0xRRGGBB, for the picture.
    pub background: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub square: bool,
    pub picked: bool,
}

/// Every theme, the picked one marked (Graphite when the setting names none we know).
pub fn theme_cards(theme_setting: Option<&str>) -> Vec<ThemeCard> {
    let picked = theme_setting.filter(|n| THEMES.iter().any(|t| t.name == *n)).unwrap_or(THEMES[0].name);
    THEMES
        .iter()
        .map(|t: &Theme| ThemeCard {
            name: t.name,
            description: t.description,
            background: t.background,
            sidebar: t.sidebar,
            surface: t.surface,
            text: t.text,
            muted: t.muted,
            accent: t.accent,
            square: t.square,
            picked: t.name == picked,
        })
        .collect()
}

/// One accent to pick: its name and colour (the theme's own for the first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccentChoice {
    pub name: &'static str,
    pub colour: u32,
    pub picked: bool,
}

/// The accents, with the theme's own first, and which is picked. The setting is "#RRGGBB", or empty for the theme's
/// own, as the C# app saves it; a colour that isn't one of these (picked some other way) leaves none marked but the
/// theme's own.
pub fn accent_choices(theme: &Theme, accent_setting: Option<&str>) -> Vec<AccentChoice> {
    let picked = accent_setting.and_then(parse_hex);
    let any = ACCENTS.iter().any(|(_, c)| c.is_some() && *c == picked);
    ACCENTS
        .iter()
        .map(|(name, colour)| AccentChoice {
            name,
            colour: colour.unwrap_or(theme.accent),
            picked: match colour {
                None => !any,
                Some(c) => Some(*c) == picked,
            },
        })
        .collect()
}

/// The accent setting for a choice: "#RRGGBB", or "" for the theme's own.
pub fn accent_setting(index: usize) -> Option<String> {
    let (_, colour) = ACCENTS.get(index)?;
    Some(colour.map_or_else(String::new, |c| format!("#{c:06X}")))
}

/// Which of [`FONTS`] is picked: the theme's own (0) unless the setting names another we have.
pub fn font_index(setting: Option<&str>) -> usize {
    setting.filter(|f| font_named(f).is_some()).and_then(|f| FONTS.iter().position(|n| *n == f)).unwrap_or(0)
}

/// The size choices as shown ("100%").
pub fn size_labels() -> Vec<String> {
    SIZES.iter().map(|s| format!("{s}%")).collect()
}

/// Which of [`SIZES`] is picked.
pub fn size_index(setting: Option<&str>) -> usize {
    let size = size_from_setting(setting);
    SIZES.iter().position(|s| *s == size).unwrap_or(3)
}

/// The start page choices: every place, then "Last page I used".
pub fn start_choices() -> Vec<&'static str> {
    Place::ALL.iter().map(|p| p.name()).chain([LAST_PAGE_CHOICE]).collect()
}

/// Which start page choice is picked. The C# app's names count as the places they became (Projects is Songs).
pub fn start_index(setting: Option<&str>) -> usize {
    match setting {
        None => 0,
        Some(LAST_PAGE_CHOICE) => Place::ALL.len(),
        Some(name) => Place::from_page_name(name).index(),
    }
}

/// The setting for a start page choice.
pub fn start_setting(index: usize) -> Option<&'static str> {
    start_choices().get(index).copied()
}

/// What a pace does on this computer, under its choices, and that it takes over at the next start.
pub fn pace_note(pace: Pace, chosen: Pace, cores: usize) -> String {
    let threads = pace.threads(cores);
    let what = match pace {
        Pace::Gentle => format!(
            "Background work uses up to {threads} of your {cores} processor threads, so the app stays smooth while it works."
        ),
        Pace::Balanced => format!("Background work uses up to {threads} of your {cores} processor threads."),
        Pace::Fast => format!(
            "Background work uses all {cores} of your processor threads, always at low priority, so it finishes soonest."
        ),
    };
    if pace == chosen {
        what
    } else {
        format!("{what} From the next time the app starts: it's using {} now.", chosen.name())
    }
}

/// The sound output list: the computer's default first, then each output there is now, and the one saved when it
/// isn't there now (unplugged). Each line's label and the name it saves ("" for the default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outputs {
    pub labels: Vec<String>,
    pub names: Vec<String>,
    pub picked: usize,
}

/// The list from the outputs there are (the computer's default first, as the player lists them) and the saved name.
/// `windows`: Windows says it's "Windows' default output"; elsewhere "the computer's".
pub fn outputs(there: &[String], saved: Option<&str>, windows: bool) -> Outputs {
    let default = if windows { "Windows' default output" } else { "The computer's default output" };
    let first = match there.first() {
        Some(now) if windows => format!("{default} (now {now})"),
        _ => default.to_owned(),
    };
    let mut labels = vec![first];
    let mut names = vec![String::new()];
    for name in there {
        labels.push(name.clone());
        names.push(name.clone());
    }
    let saved = saved.filter(|s| !s.is_empty());
    if let Some(s) = saved
        && !there.iter().any(|n| n == s)
    {
        labels.push(format!("{s} (not there now)"));
        names.push(s.to_owned());
    }
    let picked = saved.and_then(|s| names.iter().position(|n| n == s)).unwrap_or(0);
    Outputs { labels, names, picked }
}

/// Where sounds go, under the list: the output in use (once a sound has opened one) or why sound can't go where chosen.
pub fn output_note(open: Option<&str>, problem: Option<&str>) -> String {
    match (problem, open) {
        (Some(p), _) => p.to_owned(),
        (None, Some(name)) => format!("Sounds play through {name}."),
        (None, None) => "Nothing has played yet: the output opens with the first sound.".to_owned(),
    }
}

/// One group of folders on the Folders tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderGroup {
    pub title: &'static str,
    /// The list it changes, if it can be changed here (the moved plugin data can't: it's moved from a plugin's card).
    pub list: Option<FolderList>,
    pub note: &'static str,
    pub folders: Vec<String>,
    /// Shown when there are none.
    pub empty: &'static str,
}

/// What the Folders tab shows, as the C# app keeps it in library.db: the project folders (`roots`), sample folders,
/// MIDI folders, plugin folders (the standard ones when none were chosen) and plugin data moved to another drive.
pub fn folder_groups(
    projects: Vec<String>,
    samples: Vec<String>,
    midi: Vec<String>,
    plugins: Vec<String>,
    plugin_defaults: Vec<String>,
    moved: &[MovedFolder],
) -> Vec<FolderGroup> {
    let plugins_are_defaults = plugins.is_empty();
    vec![
        FolderGroup {
            title: "Projects",
            list: Some(FolderList::Projects),
            note: "Searched for Bitwig, FL Studio, Studio One and Ableton Live projects, subfolders too. Autosaves, backups \
                   and the demo songs that came with your DAWs are skipped.",
            folders: projects,
            empty: "No project folders yet.",
        },
        FolderGroup {
            title: "Samples",
            list: Some(FolderList::Samples),
            note: "Your sample libraries: what Sounds shows, and where missing samples are looked for. Each folder says \
                   what the last scan found in it, and how far one going now is; once a scan finds new sounds, the \
                   samples your songs miss are looked for again.",
            folders: samples,
            empty: "No sample folders yet.",
        },
        FolderGroup {
            title: "MIDI",
            list: Some(FolderList::Midi),
            note: "Your MIDI packs, read for the MIDI page beside the MIDI inside your songs.",
            folders: midi,
            empty: "No MIDI folders yet.",
        },
        FolderGroup {
            title: "Plugins",
            list: Some(FolderList::Plugins),
            note: if plugins_are_defaults {
                "Where your VST3, CLAP and VST2 plugins are installed: the standard folders, as none were chosen."
            } else {
                "Where your VST3, CLAP and VST2 plugins are installed."
            },
            folders: if plugins_are_defaults { plugin_defaults } else { plugins },
            empty: "No plugin folders.",
        },
        FolderGroup {
            title: "Plugin data on other drives",
            list: None,
            note: "Plugin folders moved off their drive, and where they are now. Move one from its plugin's card.",
            folders: moved.iter().map(|m| format!("{}  →  {}", m.from, m.to)).collect(),
            empty: "Nothing moved yet.",
        },
    ]
}

/// What a sample folder's row says of scanning it ([`crate::sound_scan::state`]), short enough for the row's right
/// side: how many sounds it has and when it was last scanned, or how far the scan going now is. `today` is the date
/// now, so a scan from today shows its time alone.
pub fn sample_folder_state(folder: &str, state: Option<&ScanState>, today: NaiveDate) -> String {
    let Some(state) = state else {
        return "Not scanned yet".to_owned();
    };
    // Added after this scan started: not in it, whatever it's doing.
    if !state.looking && state.folder(folder).is_none() || state.looking && !state.scans(folder) {
        return match (&state.stopped, state.running) {
            (Some(_), false) if state.folders.is_empty() => "Scan stopped: the log says why".to_owned(),
            _ => "Waiting to be scanned".to_owned(),
        };
    }
    if state.looking {
        return "Looking for sounds\u{2026}".to_owned();
    }
    let when = |at: NaiveDateTime| {
        if at.date() == today { at.format("%H:%M").to_string() } else { at.format("%-d %b %H:%M").to_string() }
    };
    let Some(f) = state.folder(folder) else {
        return "Waiting to be scanned".to_owned();
    };
    if f.away {
        return match state.ended {
            Some(at) => format!("Couldn't be read at {}", when(at)),
            None => "Couldn't be read".to_owned(),
        };
    }
    if state.running && f.listened < f.to_listen {
        return format!("Listening: {} of {} new", thousands(f.listened), thousands(f.to_listen));
    }
    let mut line = match f.files {
        0 => "No sounds".to_owned(),
        1 => "1 sound".to_owned(),
        n => format!("{} sounds", thousands(n)),
    };
    if f.listened < f.to_listen {
        line.push_str(&format!(", {} not listened to yet", thousands(f.to_listen - f.listened)));
    }
    if f.unreadable > 0 {
        line.push_str(&format!(", {} unreadable", thousands(f.unreadable)));
    }
    match state.ended {
        Some(at) => format!("{line} \u{b7} scanned {}", when(at)),
        None => format!("{line} \u{b7} up to date"),
    }
}

/// The line under the Folders tab's title.
pub const FOLDERS_NOTE: &str = "The folders the app looks in, and at the bottom the one it puts exports in. Adding \
    or removing one never moves or deletes anything on disk, and a project folder taken off keeps its songs listed. \
    The Songs page looks through a new project folder straight away and lists its saves once they're read, Sounds \
    looks through a new sample folder for sounds straight away, and MIDI reads a new folder of MIDI files straight \
    away, or when you first open its page.";

/// The folder picker's title for a list.
pub fn pick_title(list: FolderList) -> &'static str {
    match list {
        FolderList::Projects => "Choose a folder with music projects",
        FolderList::Samples => "Choose a sample library folder",
        FolderList::Midi => "Choose a folder of MIDI packs",
        FolderList::Plugins => "Choose a plugin folder (VST3, CLAP or VST2)",
    }
}

/// What a folder change to `list` did, in words: none when it changed nothing worth saying. A project folder says
/// when Songs takes it up, as the tab's line does (review X1-1), a sample folder that Sounds looks through it now,
/// when it does (`scanning`, review X2-4), and a MIDI folder when MIDI reads it (the 19 December 2026 review's ZL-1).
pub fn folder_change_note(
    list: FolderList,
    added: bool,
    folder: &str,
    done: Result<bool, String>,
    scanning: bool,
) -> Option<String> {
    let songs = list == FolderList::Projects;
    match done {
        // Songs isn't reading yet, or couldn't read the library (`scanning` false): it takes the folder up at its next
        // look, or the next start.
        Ok(true) if songs && !scanning => Some(if added {
            format!("Added {folder}. Songs lists the saves in it from the next start.")
        } else {
            format!(
                "Took {folder} off the list. Nothing on disk was changed, and its songs stay listed; Songs stops \
                 watching it from the next start."
            )
        }),
        Ok(true) => Some(match (added, songs) {
            (true, false) if list == FolderList::Samples && scanning => {
                format!("Added {folder}. Sounds is looking through it for new sounds: its row says how far it is.")
            }
            (true, false) if list == FolderList::Midi && scanning => {
                format!("Added {folder}. MIDI is reading it: the rail on the left says how far it is.")
            }
            // Its page hasn't been opened yet, and reads every folder then.
            (true, false) if list == FolderList::Midi => {
                format!("Added {folder}. MIDI reads it when you open its page.")
            }
            (true, false) => format!("Added {folder}."),
            (true, true) => {
                format!("Added {folder}. Songs is looking through it and lists its saves once they're read.")
            }
            (false, false) => format!("Took {folder} off the list. Nothing on disk was changed."),
            (false, true) => format!(
                "Took {folder} off the list. Nothing on disk was changed, and its songs stay listed; Songs stops \
                 watching it now."
            ),
        }),
        Ok(false) if added => Some(format!("{folder} is already on the list.")),
        Ok(false) => None,
        Err(e) => Some(format!("Nothing was changed: {e}")),
    }
}

/// The Folders tab's card on where exports go: its title and what it's for.
pub const EXPORTS_TITLE: &str = "Exports";
pub const EXPORTS_NOTE: &str = "Where the app puts what it makes for you: kits from Sounds (in Kits), copies of \
    songs for another DAW and presets exported on Presets (in a folder named after each song), MIDI parts sent to \
    Bitwig (in MIDI browser), and trimmed copies of sounds (in Trimmed sounds). If the folder you choose isn't there when you export (its drive unplugged, say), the export stops \
    and says so, rather than going anywhere else.";

/// The folder picker's title for the export folder.
pub const EXPORTS_PICK_TITLE: &str = "Choose the folder exports go into";

/// What the Exports card shows: the folder exports go into, a line under it, and which buttons it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportsCard {
    /// The folder, or empty when there's none to show.
    pub folder: String,
    pub note: String,
    /// A folder was chosen, so "Use Documents" can go back to the app's own.
    pub chosen: bool,
    /// The folder is there now, so Open can show it.
    pub there: bool,
}

/// The Exports card, from the export folder setting as the library keeps it (`setting`), where an export would write
/// with it (`checked`, as every export checks it: [`crate::bitwig_convert::export_folder`]), and whether that folder is
/// there now.
pub fn exports_card(setting: Option<&str>, checked: &Result<PathBuf, String>, there: bool) -> ExportsCard {
    let set = setting.map(str::trim).filter(|s| !s.is_empty());
    let chosen = set.is_some();
    match checked {
        Ok(folder) => ExportsCard {
            folder: folder.display().to_string(),
            note: match (chosen, there) {
                (true, _) => String::new(),
                (false, true) => format!("The app's own choice: {} in your Documents folder.", name_of(folder)),
                (false, false) => format!(
                    "The app's own choice: {} in your Documents folder, made the first time something is exported.",
                    name_of(folder)
                ),
            },
            chosen,
            there,
        },
        // What an export would say now: it would stop.
        Err(why) => ExportsCard { folder: set.unwrap_or_default().to_owned(), note: why.clone(), chosen, there: false },
    }
}

/// A folder's own name, to say where in Documents exports go ("DAWmate Exports").
/// Either slash counts, so a Windows path reads the same on every system.
fn name_of(folder: &Path) -> String {
    let whole = folder.display().to_string();
    let trimmed = whole.trim_end_matches(['\\', '/']);
    trimmed.rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).unwrap_or(trimmed).to_owned()
}

/// What choosing the export folder (`Some`) or going back to Documents (`None`) did, in words: none when it changed
/// nothing.
pub fn export_change_note(folder: Option<&str>, done: Result<bool, String>) -> Option<String> {
    match done {
        Ok(true) => Some(match folder {
            Some(folder) => format!("Exports now go into {folder}."),
            None => "Exports go into the app's own folder in your Documents folder again.".to_owned(),
        }),
        Ok(false) => None,
        Err(e) => Some(format!("The export folder wasn't changed: {e}")),
    }
}

/// One line of the About part or the Developer tab: what it is and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub what: &'static str,
    pub value: String,
    /// What its button does to it, if it has one.
    pub button: Option<FactButton>,
}

/// A Developer fact's button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactButton {
    /// Open the folder.
    Open,
    /// Show the file in its folder.
    Show,
}

impl FactButton {
    pub fn name(self) -> &'static str {
        match self {
            FactButton::Open => "Open",
            FactButton::Show => "Show",
        }
    }
}

/// The Developer tab's facts: the build, and where the app keeps its files and logs.
pub fn developer_facts(version: &str, debug: bool, data: &Path, logs: &Path, log_file: Option<&Path>) -> Vec<Fact> {
    vec![
        Fact { what: "Version", value: version.to_owned(), button: None },
        Fact {
            what: "Build",
            value: if debug { "Debug (the launcher's: slower, with checks)" } else { "Release" }.to_owned(),
            button: None,
        },
        Fact { what: "Data folder", value: data.display().to_string(), button: Some(FactButton::Open) },
        Fact { what: "Logs folder", value: logs.display().to_string(), button: Some(FactButton::Open) },
        match log_file {
            Some(p) => Fact { what: "This run's log", value: p.display().to_string(), button: Some(FactButton::Show) },
            None => {
                Fact { what: "This run's log", value: "Not written (the log couldn't start)".to_owned(), button: None }
            }
        },
    ]
}

/// One line of the Shortcuts tab: a page's heading (only `page` set) or an action with its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyLine {
    /// The page's name on a heading line; empty on an action's line.
    pub page: &'static str,
    pub id: &'static str,
    pub what: &'static str,
    /// Its key now, or "None".
    pub key: String,
    /// Not the key it started with, so Default can put that back.
    pub changed: bool,
    /// The key it starts with, for the Default button's tooltip.
    pub starts: String,
}

/// The Shortcuts tab's lines: the keys that work everywhere, then each page's own, each under its page's name. An
/// app-wide action that isn't built yet isn't listed, as on the key sheet, so every key here works (the whole-app
/// review of 10 Nov, X3-1). With words in `search`, only the actions with every word in what they do, their key or
/// their page's name, capitals aside, and only the pages that have one (the UX review of 10 Nov, C3: about 85 keys
/// in one list).
pub fn key_lines(keys: &crate::shortcuts::Shortcuts, search: &str) -> Vec<KeyLine> {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    let mut out = Vec::new();
    let mut last = "";
    for (page, a) in crate::shortcuts::all_actions().filter(|(page, a)| crate::shortcuts::is_listed(page, a.id)) {
        let key = keys.shown_key(a.id);
        if !words.is_empty() {
            let hay = format!("{}\n{}\n{}", a.what, key, page).to_lowercase();
            if !words.iter().all(|w| hay.contains(w)) {
                continue;
            }
        }
        if page != last {
            out.push(KeyLine { page, id: "", what: "", key: String::new(), changed: false, starts: String::new() });
            last = page;
        }
        out.push(KeyLine {
            page: "",
            id: a.id,
            what: a.what,
            key: if key.is_empty() { "None".to_owned() } else { key },
            changed: keys.is_changed(a.id),
            starts: if a.default_key.is_empty() {
                "It starts with no key".to_owned()
            } else {
                format!("It starts as {}", crate::shortcuts::shown(a.default_key))
            },
        });
    }
    out
}

/// The Shortcuts tab's words above the list.
pub const KEYS_NOTE: &str = "Keys that work on every page come first, then each page's own. Click a key and press the \
                             one you want (Esc stops listening); the same idea has the same key on every page. F12 \
                             writes a note, and F1 or ? on a page shows its help and keys.";

/// How a DAW's link stands, for a row on the DAWs tab: a short state, whether it's working, and the facts under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DawStatus {
    pub daw: &'static str,
    pub state: String,
    /// Whether the link answers and the app could send to it now.
    pub ok: bool,
    pub facts: Vec<Fact>,
}

/// Bitwig's row before it's been checked.
pub fn bitwig_checking() -> DawStatus {
    DawStatus { daw: "Bitwig Studio", state: "Checking\u{2026}".to_owned(), ok: false, facts: Vec::new() }
}

/// Bitwig's row from what the link said when the app connected (`mo_dawlink::bitwig::Bitwig::check`). Only reads:
/// nothing is sent to the project.
pub fn bitwig_status(checked: &Result<mo_dawlink::bitwig::Hello, mo_dawlink::bitwig::Error>) -> DawStatus {
    use mo_dawlink::bitwig::Error;
    let fact = |what, value: String| Fact { what, value, button: None };
    let hello = match checked {
        Ok(hello) => hello,
        Err(Error::NotRunning) => {
            return DawStatus {
                daw: "Bitwig Studio",
                state: "Not answering".to_owned(),
                ok: false,
                facts: vec![fact("What to check", Error::NotRunning.to_string())],
            };
        }
        Err(e) => {
            return DawStatus {
                daw: "Bitwig Studio",
                state: "Not linked".to_owned(),
                ok: false,
                facts: vec![fact("What happened", e.to_string())],
            };
        }
    };
    let mut facts = Vec::new();
    let product = if hello.product.is_empty() { "Bitwig Studio" } else { hello.product.as_str() };
    facts.push(fact("Bitwig", format!("{product} {}", hello.version).trim_end().to_owned()));
    let mut answering = hello.answering();
    if let Some(first) = answering.get(..1) {
        answering = first.to_uppercase() + &answering[1..];
    }
    facts.push(fact("Answering", answering));
    if hello.error.is_none() {
        let project = if hello.project.is_empty() { "A new project, not saved yet" } else { hello.project.as_str() };
        let unsaved = if hello.modified { " \u{b7} unsaved changes" } else { "" };
        facts.push(fact("Open project", format!("{project}{unsaved}")));
        facts.push(fact(
            "Changes from the app",
            if hello.changes {
                "Allowed".to_owned()
            } else {
                "Off: turn on \u{201c}Let the app make changes\u{201d} in Bitwig (Settings > Controllers > DAWmate) \
                 to send sounds and kits"
                    .to_owned()
            },
        ));
        if let Some(back) = hello.loopback {
            facts.push(fact(
                "Loopback MIDI",
                if back {
                    "Working".to_owned()
                } else {
                    format!(
                        "Not coming back: set the controller's MIDI in and out to \u{201c}{}\u{201d} (or \u{201c}{}\u{201d}, \
                         its first name, if that's the loopMIDI port you have)",
                        mo_dawlink::bitwig::LOOPBACK_PORT,
                        mo_dawlink::bitwig::FIRST_LOOPBACK_PORT
                    )
                },
            ));
        }
    }
    let (state, ok) = match hello.can_send() {
        Ok(()) => ("Linked".to_owned(), true),
        Err(Error::NotStarted(_)) => ("Linked, but not working fully".to_owned(), false),
        Err(Error::OldLink) => ("Linked, but too old to send to".to_owned(), false),
        Err(_) => ("Linked, reading only".to_owned(), false),
    };
    if let Err(why) = hello.can_send()
        && !matches!(why, Error::ChangesOff)
    {
        facts.push(fact("Sending", why.to_string()));
    }
    DawStatus { daw: "Bitwig Studio", state, ok, facts }
}

/// FL Studio's row: whether the DAWmate script is installed (none while it's being looked at), where it goes, and how to
/// set FL Studio up for Play in FL Studio on the MIDI page, which plays through the port the script is on. `without`:
/// the folders with no copy of it ([`mo_dawlink::scripts::fl_without`]).
pub fn fl_status(state: Option<ScriptState>, folders: &[PathBuf], without: &[PathBuf]) -> DawStatus {
    let fact = |what, value: String| Fact { what, value, button: None };
    let (words, ok) = match state {
        None => ("Looking\u{2026}", false),
        Some(_) if folders.is_empty() => ("No FL Studio folder found", false),
        Some(ScriptState::Installed) => ("Script installed", true),
        Some(ScriptState::Outdated) => ("Script out of date", false),
        Some(ScriptState::SomeWithout) => ("Script not in every folder", false),
        Some(ScriptState::NotInstalled) => ("Script not installed", false),
    };
    let mut facts = goes_into(state, folders, without);
    if folders.is_empty() {
        facts.push(fact(
            "Looked in",
            "Documents\\Image-Line\\FL Studio, and above each project folder, for a folder with Settings, Presets and \
             Projects in it"
                .to_owned(),
        ));
    }
    facts.push(fact("Then", format!("FL Studio loads the script when it starts. {}", crate::daw_links::FL_SET_UP)));
    DawStatus { daw: "FL Studio", state: words.to_owned(), ok, facts }
}

/// The folders a link goes into, a line each; with a copy in some of them only, the ones without say so.
fn goes_into(state: Option<ScriptState>, folders: &[PathBuf], without: &[PathBuf]) -> Vec<Fact> {
    let line = |f: &PathBuf| match state {
        Some(ScriptState::SomeWithout) if without.contains(f) => format!("{} (not in it yet)", f.display()),
        _ => f.display().to_string(),
    };
    folders.iter().map(|f| Fact { what: "Goes into", value: line(f), button: None }).collect()
}

/// The lines Bitwig's row adds for the extension the app installs: whether the one in Bitwig's folders is the app's
/// own, and where it goes. `built` is the app's own copy's version (none inside when its manifest doesn't say), or
/// none when the app has no copy (the launcher builds it when a JDK is installed). `without`: the folders with no copy
/// of it ([`mo_dawlink::scripts::bitwig_without`]). Gives the Install button's words too, or "" for none.
pub fn bitwig_extension_facts(
    state: Option<ScriptState>,
    built: Option<Option<String>>,
    folders: &[PathBuf],
    without: &[PathBuf],
) -> (Vec<Fact>, &'static str) {
    let fact = |what, value: String| Fact { what, value, button: None };
    let Some(state) = state else { return (Vec::new(), "") };
    let Some(version) = built else {
        return (
            vec![fact(
                "Extension",
                "The app has no copy of the extension to install: the launcher builds it when a JDK is installed \
                 (winget install Microsoft.OpenJDK.21)."
                    .to_owned(),
            )],
            "",
        );
    };
    let version = version.map_or_else(String::new, |v| format!(" {v}"));
    let mut facts = vec![fact(
        "Extension",
        match state {
            ScriptState::Installed => format!("The app's own{version} is installed"),
            ScriptState::SomeWithout => format!("The app's own{version} is installed, but not in every folder"),
            ScriptState::Outdated => format!("Another copy is installed; the app has{version}"),
            ScriptState::NotInstalled => format!("Not installed; the app has{version}"),
        },
    )];
    if folders.is_empty() {
        // Not "or chosen in the old app": that app is retired, and it shares the libraries. The card's Choose folder…
        // is how (the whole-app review of 10 Nov, X3-5).
        facts.push(fact("Goes into", "No Bitwig Studio folder found in Documents: choose it".to_owned()));
        return (facts, "");
    }
    facts.extend(goes_into(Some(state), folders, without));
    let button = match state {
        ScriptState::NotInstalled | ScriptState::SomeWithout => "Install",
        ScriptState::Outdated => "Update",
        ScriptState::Installed => "Install again",
    };
    (facts, button)
}

/// Bitwig's user folders that aren't there now and so are left out, a line each on its row
/// ([`mo_dawlink::scripts::leave_out_away`]).
pub fn bitwig_away_facts(away: &[PathBuf]) -> Vec<Fact> {
    let line = |f: &PathBuf| Fact { what: "Left out", value: format!("{} isn't there now", f.display()), button: None };
    away.iter().map(line).collect()
}

/// How the app's CLAP plugin stands, for its row on the DAWs tab (the 26 Nov review's DK-2): found away from the
/// window, as the links are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLook {
    /// The installer's copy beside this app (`plugins\DAWmate.clap`) is there: none in a launcher build.
    pub source: bool,
    /// The shared CLAP folder it goes into (`Common Files\CLAP`): none where there's no such folder (not Windows).
    pub folder: Option<PathBuf>,
    /// Whether the one in the folder is the installer's copy, byte for byte (only known with `source`).
    pub state: ScriptState,
    /// A test plugin put in by hand (`tools/dev/install-test-plugin.ps1`), when there's one.
    pub test_plugin: Option<PathBuf>,
    /// The app's own files there that Take out would take out (`mo_dawlink::scripts::clap_installed_files`).
    pub files: Vec<PathBuf>,
    /// Windows' administrator question can be asked from this run (both Install and Take out need it). On a Mac,
    /// always: the user's own CLAP folder needs nobody's Yes.
    pub can_ask: bool,
    /// On a Mac: the folder is the user's own, so nothing asks first, and the plugin is a bundle folder.
    pub mac: bool,
}

/// The plugin row on the DAWs tab: how it stands, the facts under it, its Install button's words ("" for none), and
/// whether it has Take out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginRow {
    pub status: DawStatus,
    pub install: &'static str,
    pub take_out: bool,
}

/// The plugin row's title, also what its Take out ask is kept under.
pub const PLUGIN_ROW: &str = "DAWmate plugin";

/// The plugin row from how it stands (none while it's being looked at).
pub fn plugin_row(look: Option<&PluginLook>) -> PluginRow {
    let fact = |what, value: String| Fact { what, value, button: None };
    let row = |state: &str, ok, facts, install, take_out| PluginRow {
        status: DawStatus { daw: PLUGIN_ROW, state: state.to_owned(), ok, facts },
        install,
        take_out,
    };
    let Some(look) = look else { return row("Looking\u{2026}", false, Vec::new(), "", false) };
    let Some(folder) = &look.folder else {
        let facts = vec![fact(
            "Goes into",
            "Common Files\\CLAP, on Windows: the installed app puts it there, with Windows' Yes".to_owned(),
        )];
        return row("Only on Windows", false, facts, "", false);
    };
    let there = look.files.iter().any(|f| f.file_name().is_some_and(|n| n == mo_dawlink::scripts::CLAP_PLUGIN_NAME));
    let mut facts = vec![fact("Goes into", folder.display().to_string())];
    let take_out = look.can_ask && !look.files.is_empty();
    let (state, ok, mut install) = if let Some(test) = &look.test_plugin {
        facts.push(fact("Test plugin", test.display().to_string()));
        facts.push(fact(
            "So",
            "The app leaves its own plugin out while a test plugin is in: a DAW would list it twice. Delete the test \
             plugin by hand to use the app's own, then press Install."
                .to_owned(),
        ));
        ("A test plugin is in", true, "")
    } else if !look.source {
        facts.push(fact(
            "This copy",
            "Has no plugins\\DAWmate.clap beside it (a launcher build), so it can't put the plugin in or tell its \
             version: the installed DAWmate does that."
                .to_owned(),
        ));
        if there { ("Plugin in", true, "") } else { ("Plugin not in", false, "") }
    } else {
        match look.state {
            ScriptState::Installed => ("Plugin in", true, ""),
            ScriptState::Outdated => ("Plugin out of date", false, "Update"),
            // One folder, so never in some of them.
            ScriptState::NotInstalled | ScriptState::SomeWithout => ("Plugin not in", false, "Install"),
        }
    };
    if !look.can_ask && (!install.is_empty() || !look.files.is_empty()) {
        install = "";
        facts.push(fact(
            "Changing it",
            "Needs Windows' administrator question, which this run of the app can't ask: start DAWmate itself"
                .to_owned(),
        ));
    }
    let then = if look.mac {
        "Every DAW finds it there: add DAWmate to a track. Close your DAWs before Install or Take out."
    } else {
        "Every DAW finds it there: add DAWmate to a track. Install and Take out ask Windows first (Yes or No), as the \
         folder is the system's; close your DAWs before either."
    };
    facts.push(fact("Then", then.to_owned()));
    row(state, ok, facts, install, take_out)
}

/// What Take out asks before it takes the app's plugin out, naming each file that goes. "" when there's nothing.
/// `mac`: on a Mac nothing asks first (the folder is the user's own).
pub fn plugin_take_out_ask(files: &[PathBuf], mac: bool) -> String {
    if files.is_empty() {
        return String::new();
    }
    let listed = files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
    let close = if mac { "Close your DAWs first." } else { "Close your DAWs first: Windows then asks (Yes or No)." };
    format!(
        "Take the DAWmate plugin out? Only the app's own file goes: {listed}. A test plugin and every other plugin there \
         stay. {close} The app leaves it out until you press Install."
    )
}

/// The title of the picker Bitwig's card opens for your Bitwig Studio folder.
pub const BITWIG_PICK_TITLE: &str = "Choose your Bitwig Studio folder";

/// The folder picker's title for one more Bitwig Library folder.
pub const BITWIG_LIBRARY_PICK_TITLE: &str = "Choose a Bitwig Library folder";

/// The Library folder a pick names: a folder Bitwig keeps in its Library (Multisamples, Wavetables, Presets, Samples,
/// ...) picked keeps the Library above it, as Fix finds a file by what comes after "Library" in its old path.
pub fn bitwig_library_from_pick(picked: &Path) -> PathBuf {
    const INSIDE: [&str; 6] = ["Multisamples", "Wavetables", "Presets", "Samples", "Templates", "Clips"];
    let inside = picked.file_name().is_some_and(|n| INSIDE.iter().any(|d| n.to_string_lossy().eq_ignore_ascii_case(d)));
    match picked.parent() {
        Some(up) if inside && up.file_name().is_some() => up.to_owned(),
        _ => picked.to_owned(),
    }
}

/// What changing the list of more Bitwig Library folders did, in words: whether it's kept past this run.
pub fn bitwig_libraries_note(kept: bool) -> String {
    let mut note =
        "Space looks in these Library folders too, the next time it looks for Bitwig copies (Measure again to look now)."
            .to_owned();
    if !kept {
        note.push_str(" It's only kept until the app closes: your settings file couldn't be read.");
    }
    note
}

/// The folders a Bitwig Studio folder has in it, that tell it from another folder.
const BITWIG_INSIDE: [&str; 3] = ["Extensions", "Library", "Projects"];

/// The Bitwig Studio folder kept for the folder picked in the picker, and whether it looks like one (with an
/// Extensions, Library or Projects folder in it). The extension goes into the Extensions folder of the folder kept, so
/// a wrong pick would put it where Bitwig never looks: the Extensions folder itself picked keeps the folder above it,
/// and a folder with a `Bitwig Studio` folder in it (Documents, or a drive, picked) keeps that one. `is_dir` looks at
/// the disk: call this away from the window (a drive may be asleep).
pub fn bitwig_folder_from_pick(picked: &Path, is_dir: impl Fn(&Path) -> bool) -> (PathBuf, bool) {
    let named = |name: &str| picked.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name));
    let inside = picked.join("Bitwig Studio");
    let folder = match picked.parent() {
        Some(up) if named("Extensions") && up.file_name().is_some() => up.to_owned(),
        _ if !named("Bitwig Studio") && is_dir(&inside) => inside,
        _ => picked.to_owned(),
    };
    let looks = BITWIG_INSIDE.iter().any(|d| is_dir(&folder.join(d)));
    (folder, looks)
}

/// What choosing your Bitwig Studio folder did, in words: the folder kept (`None` for the one in Documents), whether it
/// looks like one ([`bitwig_folder_from_pick`]), and whether it's kept past this run (not when the settings file
/// couldn't be read at the start).
pub fn bitwig_folder_note(folder: Option<&Path>, looks: bool, kept: bool) -> String {
    let mut note = match folder {
        Some(folder) => format!("Your Bitwig Studio folder is {} now.", folder.display()),
        None => "Your Bitwig Studio folder is the one in Documents again.".to_owned(),
    };
    if folder.is_some() && !looks {
        note.push_str(
            " It has no Extensions, Library or Projects folder in it, so check it's the one Bitwig uses before you press \
             Install.",
        );
    } else {
        // Choosing puts nothing in: the extension goes there with Install (ZR-1 of the 21 Dec review).
        note.push_str(" If the extension isn't in it yet, press Install to put it there.");
    }
    if !kept {
        note.push_str(" It's only kept until the app closes: your settings file couldn't be read.");
    }
    note
}

/// What installing the Bitwig extension did, in words. `was`: how it stood before. Only one that was there already is
/// one Bitwig runs, and swaps for the new one by itself; a first one is added in Bitwig by hand, once.
pub fn bitwig_installed_note(done: &BitwigInstalled, was: Option<ScriptState>) -> String {
    let mut out = String::new();
    if !done.installed.went.is_empty() {
        let then = match was {
            Some(ScriptState::Installed | ScriptState::Outdated) => {
                "Bitwig picks it up by itself (restart Bitwig if it doesn't)."
            }
            _ => crate::daw_links::BITWIG_ADD,
        };
        out = format!(
            "Installed the Bitwig extension in {}. {then}",
            done.installed.went.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(" and ")
        );
    }
    if !done.removed.is_empty() {
        out.push_str(" Took out the older copy it replaces.");
    }
    for (folder, why) in &done.installed.failed {
        out.push_str(&format!(" Couldn't put it in {}: {why}", folder.display()));
    }
    for (file, why) in &done.installed.left {
        out.push_str(&format!(" Couldn't take out the older copy {}: {why}", file.display()));
    }
    if !done.installed.failed.is_empty() || !done.installed.left.is_empty() {
        out.push_str(" If Bitwig is open, close it, then press Install again.");
    }
    out.trim_start().to_owned()
}

/// What Install did, in words.
pub fn installed_note(done: &Installed) -> String {
    let mut out = String::new();
    if !done.went.is_empty() {
        out = format!(
            "Installed the FL Studio script in {}. Restart FL Studio to load it.",
            done.went.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(" and ")
        );
    }
    if !done.removed.is_empty() {
        out.push_str(
            " Took out the copy from before the app was called DAWmate: in FL Studio's MIDI settings, pick \
                      DAWmate as the controller type of the port it was on.",
        );
    }
    for (folder, why) in &done.failed {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("Couldn't put it in {}: {why}", folder.display()));
    }
    for (file, why) in &done.left {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("Couldn't take out the older copy {}: {why}", file.display()));
    }
    out
}

/// What Take out asks before it takes the app's link out of a DAW (`bitwig`, else FL Studio): the files that go, by
/// their full paths. "" when there's nothing to take out (no Take out button then).
pub fn take_out_ask(bitwig: bool, files: &[PathBuf]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let (daw, after) = if bitwig {
        ("Bitwig", "Close Bitwig first. Bitwig stops listing DAWmate the next time it starts.")
    } else {
        (
            "FL Studio",
            "Your setting for letting the app make changes goes with the script: Install puts it back off. Close FL \
             Studio first. Its MIDI settings stop offering DAWmate the next time it starts.",
        )
    };
    let listed = files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ");
    format!(
        "Take the DAWmate link out of {daw}? Only the app's own files go: {listed}. Nothing else in {daw}'s folders \
         changes, and Install puts the link back. {after}"
    )
}

/// What Take out did, in words: that the link is out only when nothing stayed.
pub fn taken_out_note(bitwig: bool, done: &mo_dawlink::scripts::LinkRemoved) -> String {
    let daw = if bitwig { "Bitwig" } else { "FL Studio" };
    let list = |files: &mut dyn Iterator<Item = &PathBuf>| files.map(|f| f.display().to_string()).collect::<Vec<_>>();
    let gone = list(&mut done.removed.iter()).join(", ");
    let mut out = if done.failed.is_empty() {
        if gone.is_empty() { String::new() } else { format!("Took the DAWmate link out of {daw}: {gone}.") }
    } else {
        let mut out = format!("Some of the DAWmate link is still in {daw}.");
        if !gone.is_empty() {
            out.push_str(&format!(" Took out {gone}."));
        }
        for (file, why) in &done.failed {
            let why = why.trim_end_matches('.');
            out.push_str(&format!(" Couldn't take out {}: {why}.", file.display()));
        }
        out.push_str(&format!(" If {daw} is open, close it, then press Take out again."));
        out
    };
    if out.is_empty() {
        out = format!("There was nothing of the app's to take out of {daw}.");
    }
    out
}

/// The program each DAW's songs open in, a line on the DAWs tab's "Opening your songs" card (the 19 Nov review, SS-4:
/// a program picked in the C# app was used with no way to see it or go back).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DawProgram {
    /// The DAW, by the name its saves carry in the library.
    pub daw: &'static str,
    /// The program chosen (its whole path), else the words for the system's choice.
    pub program: String,
    /// Whether one is chosen: its path shows, and the line has a button to go back to the system's choice.
    pub chosen: bool,
    /// Under it, in words: that the C# app chose it, and that it wasn't there when the tab last looked.
    pub note: String,
    pub choose_tip: String,
    /// The button that goes back to the system's choice, and its tip.
    pub reset: String,
    pub reset_tip: String,
}

/// The "Opening your songs" card's title and words.
pub const PROGRAMS_TITLE: &str = "Opening your songs";

pub fn programs_intro(os: Os) -> String {
    format!(
        "The program each DAW's songs open in. With none chosen, {} picks, as it does when you open the file \
         yourself. An FL Studio song opened in Bitwig is converted first and goes to Bitwig Studio's; Open in FL \
         Studio goes to FL Studio's.",
        os.name()
    )
}

/// The lines of the "Opening your songs" card. `setting` is a setting as it stands, `changed_here` whether this app
/// changed it (else it's the C# app's), `missing` whether a program wasn't there when the tab last looked.
pub fn daw_programs(
    setting: impl Fn(&str) -> Option<String>,
    changed_here: impl Fn(&str) -> bool,
    missing: impl Fn(&str) -> bool,
    os: Os,
) -> Vec<DawProgram> {
    shell::DAW_PROGRAMS
        .iter()
        .map(|&(daw, key, ending)| {
            let chosen = setting(key).map(|e| e.trim().to_owned()).filter(|e| !e.is_empty());
            let mut notes = Vec::new();
            if let Some(exe) = &chosen {
                if !changed_here(key) {
                    notes.push("Chosen in the old app".to_owned());
                }
                if missing(exe) {
                    notes.push(format!("Not there now, so {} picks", os.name()));
                }
            }
            DawProgram {
                daw,
                chosen: chosen.is_some(),
                program: chosen.unwrap_or_else(|| format!("What {} opens {ending} files with", os.name())),
                note: notes.join(". "),
                choose_tip: format!("Pick the program {daw} songs open in"),
                reset: format!("Use {}", possessive(os)),
                reset_tip: format!("{daw} songs open in what {} opens {ending} files with again", os.name()),
            }
        })
        .collect()
}

/// "Windows' choice", "your Mac's choice".
fn possessive(os: Os) -> String {
    match os {
        Os::Windows => "Windows' choice".to_owned(),
        Os::Mac | Os::Linux => format!("{}'s choice", os.name()),
    }
}

/// What the picker for a DAW's program asks (the C# app's words), and the kinds of file it offers: an .exe on Windows,
/// an .app on a Mac, any file on Linux.
pub fn program_pick(daw: &str, os: Os) -> (String, &'static [&'static str]) {
    let kinds: &'static [&'static str] = match os {
        Os::Windows => &["exe"],
        Os::Mac => &["app"],
        Os::Linux => &[],
    };
    (format!("Choose the {daw} program"), kinds)
}

/// What the card says once a DAW's program is chosen (`None`: the system's choice again): `already`, it was the one in
/// use; `kept`, whether it's kept past this run.
pub fn program_note(daw: &str, exe: Option<&str>, already: bool, kept: bool, os: Os) -> String {
    let mut note = match exe {
        Some(exe) if already => return format!("{daw} songs already open in {exe}."),
        Some(exe) => format!("{daw} songs open in {exe} now."),
        None => format!("{daw} songs open in what {} picks again.", os.name()),
    };
    if !kept {
        note.push_str(" It's only kept until the app closes: your settings file couldn't be read.");
    }
    note
}

/// The log's line at the start: the program each DAW's songs open in, and where that choice came from.
pub fn programs_line(setting: impl Fn(&str) -> Option<String>, changed_here: impl Fn(&str) -> bool, os: Os) -> String {
    let lines: Vec<String> = shell::DAW_PROGRAMS
        .iter()
        .map(|&(daw, key, _)| match setting(key).map(|e| e.trim().to_owned()).filter(|e| !e.is_empty()) {
            Some(exe) if changed_here(key) => format!("{daw}: {exe}"),
            Some(exe) => format!("{daw}: {exe} (chosen in the C# app)"),
            None => format!("{daw}: {}", possessive(os)),
        })
        .collect();
    format!("Open uses {}", lines.join("; "))
}

/// Behind the DAWs tab's "i": what its rows are for, and what Install and Take out do.
pub const DAWS_NOTE: &str = "The app's links to Bitwig and FL Studio, and its DAWmate plugin for every DAW that takes \
    CLAP plug-ins. The installed app puts them in by itself a little after its first start, and updates them. Checking \
    Bitwig only reads. Install puts the app's own copy in the DAW's folders: on FL Studio's row its script (keeping \
    your setting for letting the app make changes), on Bitwig's its extension (close Bitwig first on Windows), on the \
    plugin's row the plugin (Windows asks first). Take out asks first, then takes only the app's own files out again \
    (FL Studio's setting goes with them); what you take out stays out until you press Install.";

/// The credit Slint's royalty-free licence asks for (decided 2026-10-30), with what it means.
pub const SLINT_CREDIT: &str =
    concat!(crate::product::name_literal!(), "'s screens are made with Slint, under its royalty-free licence.");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_folder_says_how_its_scan_went() {
        use crate::sound_scan::FolderScan;
        let day = NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let at = |d: u32, h: u32, m: u32| NaiveDate::from_ymd_opt(2026, 11, d).unwrap().and_hms_opt(h, m, 0).unwrap();
        let line = |state: Option<&ScanState>| sample_folder_state(r"I:\Old Samples", state, day);
        assert_eq!(line(None), "Not scanned yet");
        let looking = ScanState { running: true, looking: true, started: at(22, 15, 40), ..ScanState::default() };
        let looking = ScanState { scanning: vec![r"I:\Old Samples".into()], ..looking };
        assert_eq!(line(Some(&looking)), "Looking for sounds\u{2026}");
        // One added while it looks isn't in this scan.
        assert_eq!(sample_folder_state(r"K:\New", Some(&looking), day), "Waiting to be scanned");
        let folder =
            FolderScan { folder: r"I:\Old Samples".into(), files: 1_234, to_listen: 900, ..FolderScan::default() };
        let listening = ScanState {
            looking: false,
            folders: vec![FolderScan { listened: 128, ..folder.clone() }],
            ..looking.clone()
        };
        assert_eq!(line(Some(&listening)), "Listening: 128 of 900 new");
        // Another folder of the same scan, done already.
        assert_eq!(
            sample_folder_state(
                r"I:\Other",
                Some(&ScanState {
                    folders: vec![FolderScan { folder: r"I:\Other".into(), files: 3, ..FolderScan::default() }],
                    ..listening.clone()
                }),
                day
            ),
            "3 sounds \u{b7} up to date"
        );
        let done = ScanState {
            running: false,
            ended: Some(at(22, 15, 42)),
            folders: vec![FolderScan { listened: 900, unreadable: 3, ..folder.clone() }],
            ..listening.clone()
        };
        assert_eq!(line(Some(&done)), "1,234 sounds, 3 unreadable \u{b7} scanned 15:42");
        let yesterday = ScanState {
            ended: Some(at(21, 9, 5)),
            folders: vec![FolderScan { listened: 900, ..folder.clone() }],
            ..done.clone()
        };
        assert_eq!(line(Some(&yesterday)), "1,234 sounds \u{b7} scanned 21 Nov 09:05");
        let stopped = ScanState {
            stopped: Some("There isn't room on the disk.".into()),
            folders: vec![FolderScan { listened: 64, ..folder.clone() }],
            ..done.clone()
        };
        assert_eq!(line(Some(&stopped)), "1,234 sounds, 836 not listened to yet \u{b7} scanned 15:42");
        let away = ScanState { folders: vec![FolderScan { away: true, ..folder.clone() }], ..done.clone() };
        assert_eq!(line(Some(&away)), "Couldn't be read at 15:42");
        // Added after the scan.
        assert_eq!(sample_folder_state(r"K:\New", Some(&done), day), "Waiting to be scanned");
        let failed = ScanState { folders: Vec::new(), stopped: Some("busy".into()), ..done.clone() };
        assert_eq!(line(Some(&failed)), "Scan stopped: the log says why");
        let empty = ScanState { folders: vec![FolderScan { files: 0, to_listen: 0, ..folder }], ..done };
        assert_eq!(line(Some(&empty)), "No sounds \u{b7} scanned 15:42");
    }

    #[test]
    fn a_folder_inside_a_bitwig_library_picked_keeps_the_library() {
        let lib = Path::new("/K/Old/Library");
        assert_eq!(bitwig_library_from_pick(&lib.join("multisamples")), lib);
        assert_eq!(bitwig_library_from_pick(lib), lib);
        assert_eq!(bitwig_library_from_pick(Path::new("/Wavetables")), Path::new("/Wavetables"));
    }

    #[test]
    fn tabs_open_where_you_left_them_and_csharp_tabs_fold_in() {
        assert_eq!(Tab::from_setting(None), Tab::General);
        assert_eq!(Tab::from_setting(Some("Shortcuts")), Tab::Shortcuts);
        assert_eq!(Tab::from_setting(Some("DAW links")), Tab::Daws);
        assert_eq!(Tab::from_setting(Some("Sounds")), Tab::Folders);
        assert_eq!(Tab::from_setting(Some("Playground")), Tab::General);
        for t in Tab::ALL {
            assert_eq!(Tab::from_setting(Some(t.name())), t);
            assert_eq!(Tab::from_index(t.index()), Some(t));
        }
    }

    #[test]
    fn one_theme_is_picked_and_graphite_by_default() {
        let cards = theme_cards(None);
        assert_eq!(cards.len(), THEMES.len());
        assert!(cards[0].picked && cards.iter().filter(|c| c.picked).count() == 1);
        let paper = theme_cards(Some("Paper"));
        assert!(paper.iter().find(|c| c.name == "Paper").unwrap().picked);
        assert_eq!(paper.iter().filter(|c| c.picked).count(), 1);
        assert!(theme_cards(Some("Gone")).iter().find(|c| c.name == "Graphite").unwrap().picked);
    }

    #[test]
    fn accents_round_trip_as_the_csharp_app_saves_them() {
        let graphite = THEMES[0];
        let own = accent_choices(&graphite, Some(""));
        assert!(own[0].picked);
        assert_eq!(own[0].colour, graphite.accent);
        let blue = accent_choices(&graphite, Some("#4FB3FF"));
        assert!(blue[2].picked && !blue[0].picked);
        assert_eq!(accent_setting(2).as_deref(), Some("#4FB3FF"));
        assert_eq!(accent_setting(0).as_deref(), Some(""));
        assert_eq!(accent_setting(99), None);
        // A colour picked some other way: only the theme's own is marked, never nothing.
        assert!(accent_choices(&graphite, Some("#123456"))[0].picked);
    }

    #[test]
    fn fonts_sizes_and_start_pages_read_the_csharp_values() {
        assert_eq!(font_index(Some("Space (retro)")), 2);
        assert_eq!(font_index(Some("Inter")), 0);
        assert_eq!(font_index(None), 0);
        assert_eq!(size_index(Some("125")), 5);
        assert_eq!(size_index(Some("77")), 3);
        assert_eq!(size_labels()[0], "70%");
        assert_eq!(start_index(Some("Sound Lab")), Place::Sounds.index());
        assert_eq!(start_index(Some("Projects")), Place::Songs.index());
        assert_eq!(start_index(Some(LAST_PAGE_CHOICE)), Place::ALL.len());
        assert_eq!(start_setting(start_index(Some(LAST_PAGE_CHOICE))), Some(LAST_PAGE_CHOICE));
        assert_eq!(start_setting(Place::Midi.index()), Some("MIDI"));
    }

    #[test]
    fn the_pace_note_says_when_a_change_takes_over() {
        assert_eq!(
            pace_note(Pace::Gentle, Pace::Gentle, 16),
            "Background work uses up to 8 of your 16 processor threads, so the app stays smooth while it works."
        );
        assert!(
            pace_note(Pace::Balanced, Pace::Fast, 16)
                .ends_with("From the next time the app starts: it's using Fast now.")
        );
    }

    #[test]
    fn an_unplugged_output_stays_picked_and_says_so() {
        let there = vec!["Speakers".to_owned(), "Focusrite USB".to_owned()];
        let o = outputs(&there, Some("Focusrite USB"), true);
        assert_eq!(o.labels[0], "Windows' default output (now Speakers)");
        assert_eq!(o.picked, 2);
        let gone = outputs(&there, Some("MOTU M2"), true);
        assert_eq!(gone.labels.last().unwrap(), "MOTU M2 (not there now)");
        assert_eq!(gone.names[gone.picked], "MOTU M2");
        let default = outputs(&[], Some(""), false);
        assert_eq!(default.labels, vec!["The computer's default output".to_owned()]);
        assert_eq!(default.picked, 0);
        assert_eq!(output_note(Some("Speakers"), None), "Sounds play through Speakers.");
        assert_eq!(output_note(None, Some("MOTU M2 isn't connected")), "MOTU M2 isn't connected");
    }

    #[test]
    fn only_folders_and_a_written_log_have_buttons() {
        let facts = developer_facts("0.1.0 (abc)", true, Path::new("D"), Path::new("D/logs"), None);
        assert_eq!(facts.iter().filter(|f| f.button == Some(FactButton::Open)).count(), 2);
        assert_eq!(facts[4].button, None);
        let written = developer_facts("v", false, Path::new("D"), Path::new("L"), Some(Path::new("L/r.log")));
        assert_eq!(written[4].button, Some(FactButton::Show));
        assert_eq!(written[1].value, "Release");
    }

    #[test]
    fn key_lines_come_under_their_pages() {
        let mut keys = crate::shortcuts::Shortcuts::default();
        keys.set("app.fullScreen", "F6");
        keys.set("sounds.toBitwig", "");
        let lines = key_lines(&keys, "");
        assert_eq!(lines[0].page, crate::shortcuts::EVERYWHERE);
        // A search keeps the actions with every word, by what they do, their key or their page, under their pages.
        // The key as this computer names it: Cmd+F on a Mac.
        let ctrl_f_shown = crate::shortcuts::shown("Ctrl+F");
        let ctrl_f = ctrl_f_shown.to_lowercase();
        let found = key_lines(&keys, &format!("  {ctrl_f} "));
        assert!(found.iter().any(|l| l.id == "app.search"));
        assert!(found.len() < lines.len() && !found[0].page.is_empty());
        assert!(found.iter().filter(|l| l.page.is_empty()).all(|l| l.key.to_lowercase().contains(&ctrl_f)));
        let sounds = key_lines(&keys, "SOUNDS bitwig");
        assert!(sounds.iter().any(|l| l.id == "sounds.toBitwig"));
        assert!(key_lines(&keys, "no such key anywhere").is_empty());
        let heads: Vec<&str> = lines.iter().filter(|l| !l.page.is_empty()).map(|l| l.page).collect();
        let pages = ["Everywhere", "Songs", "Sounds", "Presets", "Curves", "MIDI", "Plugins", "Space", "Backup"];
        assert_eq!(heads, pages);
        let full = lines.iter().find(|l| l.id == "app.fullScreen").unwrap();
        assert_eq!((full.key.as_str(), full.changed), ("F6", true));
        assert_eq!(full.starts, "It starts as F11");
        let bitwig = lines.iter().find(|l| l.id == "sounds.toBitwig").unwrap();
        assert_eq!((bitwig.key.as_str(), bitwig.changed), ("None", true));
        let search = lines.iter().find(|l| l.id == "app.search").unwrap();
        assert_eq!((search.key.as_str(), search.changed), (ctrl_f_shown.as_str(), false));
        // Only keys that work: no Back, Forward or tabs yet, no Rescan (F5) and no page sizes (the whole-app review of
        // 10 Nov, X3-1), as on the key sheet.
        for id in
            ["app.back", "app.forward", "app.prevTab", "app.nextTab", "app.rescan", "app.fullRescan", "app.sizeUp"]
        {
            assert!(!lines.iter().any(|l| l.id == id), "{id} is listed, but does nothing yet");
        }
        assert!(lines.iter().any(|l| l.id == "app.goSpace") && lines.iter().any(|l| l.id == "space.measure"));
    }

    #[test]
    fn plugin_folders_fall_back_to_the_standard_ones() {
        let groups = folder_groups(vec![], vec![], vec![], vec![], vec!["C:\\VST3".to_owned()], &[]);
        assert_eq!(groups[3].folders, vec!["C:\\VST3".to_owned()]);
        assert!(groups[3].note.contains("standard"));
        let chosen =
            folder_groups(vec![], vec![], vec![], vec!["D:\\VST".to_owned()], vec!["C:\\VST3".to_owned()], &[]);
        assert_eq!(chosen[3].folders, vec!["D:\\VST".to_owned()]);
    }

    #[test]
    fn bitwig_rows_say_how_the_link_stands() {
        use mo_dawlink::bitwig::{Error, Hello};
        let off = bitwig_status(&Err(Error::NotRunning));
        assert_eq!((off.state.as_str(), off.ok), ("Not answering", false));
        let hello = Hello {
            link: 3,
            product: "Bitwig Studio".into(),
            version: "6.1.5".into(),
            project: "Night drive".into(),
            modified: true,
            changes: true,
            runtime: "java".into(),
            extension: "3.18".into(),
            loopback: Some(true),
            ..Hello::default()
        };
        let row = bitwig_status(&Ok(hello.clone()));
        assert_eq!((row.state.as_str(), row.ok), ("Linked", true));
        let values: Vec<&str> = row.facts.iter().map(|f| f.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "Bitwig Studio 6.1.5",
                "The DAWmate extension 3.18",
                "Night drive \u{b7} unsaved changes",
                "Allowed",
                "Working"
            ]
        );
        let reading = bitwig_status(&Ok(Hello { changes: false, ..hello.clone() }));
        assert_eq!((reading.state.as_str(), reading.ok), ("Linked, reading only", false));
        let broken = bitwig_status(&Ok(Hello { error: Some("no MIDI".into()), ..hello }));
        assert_eq!(broken.state, "Linked, but not working fully");
        assert!(broken.facts.iter().all(|f| f.what != "Open project"));
        assert!(broken.facts.last().is_some_and(|f| f.value.ends_with("Bitwig said: no MIDI")));
    }

    #[test]
    fn the_exports_card_says_where_exports_go_and_what_an_export_would_say() {
        let documents = PathBuf::from(r"C:\Users\Solomon\Documents\DAWmate Exports");
        // Nothing chosen: the app's own, in Documents, made when it's first needed.
        let card = exports_card(None, &Ok(documents.clone()), false);
        assert_eq!(card.folder, documents.display().to_string());
        assert!(card.note.starts_with("The app's own choice") && card.note.contains("made the first time"));
        assert!(!card.chosen && !card.there);
        // "" is none too (the C# app's "none"), and once it's there it's only the app's own.
        let card = exports_card(Some(" "), &Ok(documents.clone()), true);
        assert_eq!(card.note, "The app's own choice: DAWmate Exports in your Documents folder.");
        // Someone who exported before the rename keeps their folder, and is told its name.
        let first = PathBuf::from(r"C:\Users\Solomon\Documents\Music Organiser Exports");
        let card = exports_card(None, &Ok(first), true);
        assert_eq!(card.note, "The app's own choice: Music Organiser Exports in your Documents folder.");
        assert!(!card.chosen && card.there);
        // One chosen and there: just the folder.
        let card = exports_card(Some(r"K:\Exports"), &Ok(PathBuf::from(r"K:\Exports")), true);
        assert_eq!(
            (card.folder.as_str(), card.note.as_str(), card.chosen, card.there),
            (r"K:\Exports", "", true, true)
        );
        // One chosen that isn't there: what an export would say, and no Open.
        let why = r"The export folder K:\Exports isn't there. Plug its drive in, then try again.".to_owned();
        let card = exports_card(Some(r"K:\Exports"), &Err(why.clone()), false);
        assert_eq!((card.folder.as_str(), card.note, card.chosen, card.there), (r"K:\Exports", why, true, false));
        // Neither a folder nor Documents.
        let card = exports_card(None, &Err(crate::bitwig_convert::NO_EXPORT_FOLDER.to_owned()), false);
        assert_eq!((card.folder.as_str(), card.chosen), ("", false));
        assert_eq!(card.note, crate::bitwig_convert::NO_EXPORT_FOLDER);
    }

    #[test]
    fn export_folder_changes_are_said_plainly() {
        assert_eq!(
            export_change_note(Some(r"K:\Exports"), Ok(true)).as_deref(),
            Some(r"Exports now go into K:\Exports.")
        );
        assert!(export_change_note(None, Ok(true)).is_some_and(|n| n.contains("Documents folder again")));
        assert_eq!(export_change_note(Some(r"K:\Exports"), Ok(false)), None);
        assert_eq!(
            export_change_note(None, Err("locked".into())).as_deref(),
            Some("The export folder wasn't changed: locked")
        );
    }

    #[test]
    fn folder_changes_are_said_plainly() {
        let samples = FolderList::Samples;
        // A sample folder says Sounds looks through it now, when it does (review X2-4).
        assert_eq!(
            folder_change_note(samples, true, r"E:\Songs", Ok(true), true).as_deref(),
            Some(r"Added E:\Songs. Sounds is looking through it for new sounds: its row says how far it is.")
        );
        assert_eq!(
            folder_change_note(samples, true, r"E:\Songs", Ok(true), false).as_deref(),
            Some(r"Added E:\Songs.")
        );
        let midi = FolderList::Midi;
        // A MIDI folder says when it's read: now, or as the page is first opened (the 19 December 2026 review's ZL-1).
        assert_eq!(
            folder_change_note(midi, true, r"E:\Packs", Ok(true), true).as_deref(),
            Some(r"Added E:\Packs. MIDI is reading it: the rail on the left says how far it is.")
        );
        assert_eq!(
            folder_change_note(midi, true, r"E:\Packs", Ok(true), false).as_deref(),
            Some(r"Added E:\Packs. MIDI reads it when you open its page.")
        );
        let plugins = FolderList::Plugins;
        assert_eq!(folder_change_note(plugins, true, r"E:\VST3", Ok(true), false).as_deref(), Some(r"Added E:\VST3."));
        assert_eq!(
            folder_change_note(samples, true, r"E:\Songs", Ok(false), false).as_deref(),
            Some(r"E:\Songs is already on the list.")
        );
        assert_eq!(folder_change_note(samples, false, r"E:\Songs", Ok(false), false), None);
        let off = folder_change_note(samples, false, "x", Ok(true), false);
        assert!(off.is_some_and(|n| n.contains("Nothing on disk")));
        assert_eq!(
            folder_change_note(samples, true, "x", Err("locked".into()), false).as_deref(),
            Some("Nothing was changed: locked")
        );
        // A project folder says when Songs takes it up.
        let projects = FolderList::Projects;
        assert_eq!(
            folder_change_note(projects, true, r"K:\New", Ok(true), true).as_deref(),
            Some(r"Added K:\New. Songs is looking through it and lists its saves once they're read.")
        );
        let off = folder_change_note(projects, false, "x", Ok(true), true);
        assert!(off.is_some_and(|n| n.contains("stops watching it now")));
        // The Songs page isn't reading (yet): from the next start.
        let later = folder_change_note(projects, true, "x", Ok(true), false);
        assert!(later.is_some_and(|n| n.contains("from the next start")));
        let groups = folder_groups(vec![], vec![], vec![], vec![], vec![], &[]);
        let lists: Vec<_> = groups.iter().map(|g| g.list).collect();
        assert_eq!(
            lists,
            [
                Some(FolderList::Projects),
                Some(FolderList::Samples),
                Some(FolderList::Midi),
                Some(FolderList::Plugins),
                None
            ]
        );
    }

    #[test]
    fn fl_row_says_whether_the_script_is_in() {
        let folder = PathBuf::from(r"I:\FL Studio\Settings\Hardware\DAWmate");
        assert_eq!(fl_status(None, &[], &[]).state, "Looking\u{2026}");
        assert_eq!(fl_status(Some(ScriptState::NotInstalled), &[], &[]).state, "No FL Studio folder found");
        let row = fl_status(Some(ScriptState::Installed), std::slice::from_ref(&folder), &[]);
        assert_eq!((row.state.as_str(), row.ok), ("Script installed", true));
        assert_eq!(row.facts[0].value, folder.display().to_string());
        // What Play in FL Studio on the MIDI page needs is said here, in order (ZX-13, ZU-9 of the 21 Dec review).
        let then = &row.facts.last().unwrap().value;
        assert!(then.contains("loopMIDI") && then.contains("MIDI page") && !then.contains("can't talk"), "{then}");
        let old = fl_status(Some(ScriptState::Outdated), std::slice::from_ref(&folder), &[]);
        assert_eq!(old.state, "Script out of date");
        // A second FL Studio folder found later has no script yet: said, and which one.
        let two = [folder.clone(), PathBuf::from("K:")];
        let part = fl_status(Some(ScriptState::SomeWithout), &two, &two[1..]);
        assert_eq!((part.state.as_str(), part.ok), ("Script not in every folder", false));
        assert_eq!(part.facts[0].value, folder.display().to_string());
        assert_eq!(part.facts[1].value, "K: (not in it yet)");
        let done = Installed {
            went: vec![folder.clone()],
            failed: vec![(PathBuf::from("K:"), "not there".into())],
            ..Installed::default()
        };
        let note = installed_note(&done);
        assert!(note.starts_with("Installed the FL Studio script in"), "{note}");
        assert!(note.ends_with("Couldn't put it in K:: not there"), "{note}");
        // Taking out the copy from before the rename says what to pick in FL Studio.
        let done = Installed { went: vec![folder.clone()], removed: vec![folder.clone()], ..Installed::default() };
        assert!(installed_note(&done).contains("pick DAWmate as the controller type"), "{}", installed_note(&done));
    }

    #[test]
    fn bitwig_extension_lines_say_what_install_would_do() {
        let folder = PathBuf::from(r"K:\Bitwig Studio\Extensions");
        assert_eq!(bitwig_extension_facts(None, None, &[], &[]), (Vec::new(), ""));
        let (facts, button) =
            bitwig_extension_facts(Some(ScriptState::NotInstalled), None, std::slice::from_ref(&folder), &[]);
        assert_eq!(button, "");
        assert!(facts[0].value.contains("JDK"));
        let (facts, button) = bitwig_extension_facts(
            Some(ScriptState::Outdated),
            Some(Some("3.18".into())),
            std::slice::from_ref(&folder),
            &[],
        );
        assert_eq!(button, "Update");
        assert_eq!(facts[0].value, "Another copy is installed; the app has 3.18");
        assert_eq!(facts[1].value, folder.display().to_string());
        // A folder chosen since has no copy yet: never "is installed", and Install puts it there (ZR-1).
        let two = [folder.clone(), PathBuf::from("Documents")];
        let (facts, button) =
            bitwig_extension_facts(Some(ScriptState::SomeWithout), Some(Some("3.34".into())), &two, &two[..1]);
        assert_eq!(button, "Install");
        assert_eq!(facts[0].value, "The app's own 3.34 is installed, but not in every folder");
        assert_eq!(facts[1].value, format!("{} (not in it yet)", folder.display()));
        assert_eq!(facts[2].value, "Documents");
        // A folder on a drive that isn't plugged in is named (LINKS#3 of the 22 Dec review).
        let away = bitwig_away_facts(&[PathBuf::from(r"K:\Bitwig Studio")]);
        assert_eq!((away.len(), away[0].value.as_str()), (1, r"K:\Bitwig Studio isn't there now"));
        let done = BitwigInstalled {
            installed: Installed { failed: vec![(folder.clone(), "in use".into())], ..Installed::default() },
            removed: vec![],
        };
        let note = bitwig_installed_note(&done, Some(ScriptState::Outdated));
        assert!(note.ends_with("If Bitwig is open, close it, then press Install again."), "{note}");
        // The first time, it's added in Bitwig by hand; an update Bitwig picks up by itself (ZX-5).
        let done = BitwigInstalled {
            installed: Installed { went: vec![folder.clone()], ..Installed::default() },
            removed: vec![],
        };
        for (was, first) in [
            (Some(ScriptState::NotInstalled), true),
            (Some(ScriptState::SomeWithout), true),
            (Some(ScriptState::Outdated), false),
            (Some(ScriptState::Installed), false),
        ] {
            let note = bitwig_installed_note(&done, was);
            assert_eq!(note.contains("Add controller"), first, "{note}");
            assert_eq!(note.contains("by itself"), !first, "{note}");
        }
        // Take out asks first, naming every file that goes, and says what it did.
        assert_eq!(take_out_ask(true, &[]), "");
        assert_eq!(plugin_take_out_ask(&[], false), "");
        let ext = PathBuf::from("K/Extensions/DAWmate.bwextension");
        let ask = take_out_ask(true, std::slice::from_ref(&ext));
        assert!(
            ask.starts_with("Take the DAWmate link out of Bitwig?") && ask.contains("K/Extensions/DAWmate.bwextension")
        );
        let gone = mo_dawlink::scripts::LinkRemoved { removed: vec![ext.clone()], failed: vec![] };
        assert_eq!(
            taken_out_note(true, &gone),
            "Took the DAWmate link out of Bitwig: K/Extensions/DAWmate.bwextension."
        );
        let held = mo_dawlink::scripts::LinkRemoved { removed: vec![], failed: vec![(ext, "in use".into())] };
        assert_eq!(
            taken_out_note(false, &held),
            "Some of the DAWmate link is still in FL Studio. Couldn't take out K/Extensions/DAWmate.bwextension: in use. If FL \
             Studio is open, close it, then press Take out again."
        );
        // None found: the card's Choose folder… is the way, never the retired app.
        let (facts, button) = bitwig_extension_facts(Some(ScriptState::NotInstalled), Some(None), &[], &[]);
        assert_eq!(button, "");
        assert_eq!(facts[1].value, "No Bitwig Studio folder found in Documents: choose it");
    }

    #[test]
    fn the_bitwig_folder_picked_is_kept_as_bitwig_keeps_it() {
        let studio = PathBuf::from("K:").join("Bitwig Studio");
        let documents = PathBuf::from("C:").join("Users").join("S").join("Documents");
        let there = [
            studio.clone(),
            studio.join("Extensions"),
            studio.join("Library"),
            documents.clone(),
            documents.join("Bitwig Studio"),
            documents.join("Bitwig Studio").join("Projects"),
        ];
        let is_dir = |p: &Path| there.iter().any(|t| t == p);
        assert_eq!(bitwig_folder_from_pick(&studio, is_dir), (studio.clone(), true));
        // Its Extensions folder, picked by mistake: the folder above it, in any case.
        assert_eq!(bitwig_folder_from_pick(&studio.join("Extensions"), is_dir), (studio.clone(), true));
        assert_eq!(bitwig_folder_from_pick(&studio.join("extensions"), is_dir), (studio.clone(), true));
        // Documents picked, with its Bitwig Studio folder in it: that one.
        assert_eq!(bitwig_folder_from_pick(&documents, is_dir), (documents.join("Bitwig Studio"), true));
        // Its Library: kept as picked, but it doesn't look like one.
        assert_eq!(bitwig_folder_from_pick(&studio.join("Library"), is_dir), (studio.join("Library"), false));
        // A drive's own Extensions folder has no folder above it to keep: as picked.
        let root = PathBuf::from("/Extensions");
        assert_eq!(bitwig_folder_from_pick(&root, is_dir), (root.clone(), false));

        let note = bitwig_folder_note(Some(&studio), true, true);
        let install = "If the extension isn't in it yet, press Install to put it there.";
        assert_eq!(note, format!("Your Bitwig Studio folder is {} now. {install}", studio.display()));
        let note = bitwig_folder_note(Some(&root), false, true);
        assert!(note.ends_with("so check it's the one Bitwig uses before you press Install."), "{note}");
        assert_eq!(
            bitwig_folder_note(None, false, true),
            format!("Your Bitwig Studio folder is the one in Documents again. {install}")
        );
        let note = bitwig_folder_note(None, false, false);
        assert!(note.ends_with("only kept until the app closes: your settings file couldn't be read."), "{note}");
    }

    #[test]
    fn each_daw_s_program_shows_where_it_came_from_and_can_go_back_to_the_system_s_choice() {
        let fl = r"C:\Program Files\Image-Line\FL Studio 2025\FL64.exe";
        let studio_one = r"C:\Program Files\PreSonus\Studio One 6\Studio One.exe";
        // FL Studio's from the C# app, Studio One's chosen here, Bitwig's taken back to Windows' choice ("" is none).
        let settings = crate::app_settings::AppSettings::from_parts(
            Some(&format!(r#"{{"daw_exe:Studio One":{studio_one:?},"daw_exe:Bitwig Studio":""}}"#)),
            [("daw_exe:FL Studio".to_owned(), fl.to_owned()), ("daw_exe:Bitwig Studio".to_owned(), "B.exe".to_owned())]
                .into(),
        )
        .unwrap();
        let get = |key: &str| settings.get(key).map(str::to_owned);
        let here = |key: &str| settings.changed_here(key);
        let lines = daw_programs(get, here, |_| false, Os::Windows);
        let shown: Vec<_> = lines.iter().map(|l| (l.daw, l.program.as_str(), l.chosen, l.note.as_str())).collect();
        assert_eq!(
            shown,
            [
                ("Bitwig Studio", "What Windows opens .bwproject files with", false, ""),
                ("FL Studio", fl, true, "Chosen in the old app"),
                ("Studio One", studio_one, true, ""),
            ]
        );
        assert_eq!(lines[1].reset, "Use Windows' choice");
        assert_eq!(lines[1].reset_tip, "FL Studio songs open in what Windows opens .flp files with again");
        assert_eq!(lines[1].choose_tip, "Pick the program FL Studio songs open in");
        // A program that wasn't there when the tab looked says so.
        let gone = daw_programs(get, here, |exe| exe == fl, Os::Windows);
        assert_eq!(gone[1].note, "Chosen in the old app. Not there now, so Windows picks");
        assert_eq!(gone[2].note, "");
        assert_eq!(daw_programs(|_| None, |_| false, |_| true, Os::Mac)[0].reset, "Use your Mac's choice");
        assert_eq!(
            programs_line(get, here, Os::Windows),
            format!(
                "Open uses Bitwig Studio: Windows' choice; FL Studio: {fl} (chosen in the C# app); Studio One: {studio_one}"
            )
        );
        assert!(programs_intro(Os::Windows).contains("With none chosen, Windows picks"));
        assert!(programs_intro(Os::Windows).contains("An FL Studio song opened in Bitwig is converted first"));
        assert_eq!(program_pick("FL Studio", Os::Windows), ("Choose the FL Studio program".to_owned(), &["exe"][..]));
        assert_eq!(program_pick("Bitwig Studio", Os::Mac).1, ["app"]);
        assert!(program_pick("Bitwig Studio", Os::Linux).1.is_empty());
        assert_eq!(
            program_note("FL Studio", Some(fl), false, true, Os::Windows),
            format!("FL Studio songs open in {fl} now.")
        );
        assert_eq!(
            program_note("FL Studio", Some(fl), true, false, Os::Windows),
            format!("FL Studio songs already open in {fl}.")
        );
        assert_eq!(
            program_note("FL Studio", None, false, true, Os::Windows),
            "FL Studio songs open in what Windows picks again."
        );
        assert!(
            program_note("FL Studio", None, false, false, Os::Windows)
                .ends_with("your settings file couldn't be read.")
        );
    }

    #[test]
    fn the_c_sharp_app_s_choice_of_each_daw_s_program_is_read() {
        for (daw, key, _) in shell::DAW_PROGRAMS {
            assert!(crate::app_settings::FROM_CSHARP.contains(&key), "{daw}");
        }
    }
    /// A look at the plugin on a PC where Windows can be asked (no real folders: the facts as found).
    fn plugin_look(state: ScriptState, files: &[&str]) -> PluginLook {
        let folder = PathBuf::from(r"C:\Program Files\Common Files\CLAP");
        PluginLook {
            source: true,
            files: files.iter().map(|f| folder.join(f)).collect(),
            folder: Some(folder),
            state,
            test_plugin: None,
            can_ask: true,
            mac: false,
        }
    }

    /// The 26 Nov review's DK-2: the plugin's row says how it stands and offers Install, Update and Take out.
    #[test]
    fn the_plugin_row_says_how_it_stands() {
        let looking = plugin_row(None);
        assert_eq!((looking.status.state.as_str(), looking.install, looking.take_out), ("Looking\u{2026}", "", false));
        let out = plugin_row(Some(&plugin_look(ScriptState::NotInstalled, &[])));
        assert_eq!(
            (out.status.state.as_str(), out.status.ok, out.install, out.take_out),
            ("Plugin not in", false, "Install", false)
        );
        assert_eq!(out.status.daw, PLUGIN_ROW);
        assert_eq!(out.status.facts[0].value, r"C:\Program Files\Common Files\CLAP");
        let old = plugin_row(Some(&plugin_look(ScriptState::Outdated, &["DAWmate.clap"])));
        assert_eq!((old.status.state.as_str(), old.install, old.take_out), ("Plugin out of date", "Update", true));
        let ours = plugin_row(Some(&plugin_look(ScriptState::Installed, &["DAWmate.clap"])));
        assert_eq!(
            (ours.status.state.as_str(), ours.status.ok, ours.install, ours.take_out),
            ("Plugin in", true, "", true)
        );
        // Only a part file a cut-off install left: Take out tidies it, Install puts the plugin in.
        let part = plugin_row(Some(&plugin_look(ScriptState::NotInstalled, &["DAWmate.clap.mo-part"])));
        assert_eq!((part.install, part.take_out), ("Install", true));
    }

    #[test]
    fn the_plugin_row_never_offers_what_cant_be_done() {
        // A launcher build: no plugin beside it to put in, so no Install (Take out of the installed app's one is fine).
        let launcher = PluginLook { source: false, ..plugin_look(ScriptState::NotInstalled, &["DAWmate.clap"]) };
        let row = plugin_row(Some(&launcher));
        assert_eq!((row.status.state.as_str(), row.install, row.take_out), ("Plugin in", "", true));
        assert!(row.status.facts.iter().any(|f| f.value.contains("a launcher build")), "{:?}", row.status.facts);
        let launcher = PluginLook { source: false, ..plugin_look(ScriptState::NotInstalled, &[]) };
        let row = plugin_row(Some(&launcher));
        assert_eq!((row.status.state.as_str(), row.install, row.take_out), ("Plugin not in", "", false));
        // A test plugin put in by hand: no Install (a DAW would list it twice); the app's own can still come out.
        let test = PluginLook {
            test_plugin: Some(PathBuf::from(r"C:\Program Files\Common Files\CLAP\DAWmate (test).clap")),
            ..plugin_look(ScriptState::NotInstalled, &[])
        };
        let row = plugin_row(Some(&test));
        assert_eq!((row.status.state.as_str(), row.install, row.take_out), ("A test plugin is in", "", false));
        let both = PluginLook { files: vec![PathBuf::from("DAWmate.clap")], ..test };
        assert!(plugin_row(Some(&both)).take_out);
        // Windows' question can't be asked from this run: nothing to press.
        let no_ask = PluginLook { can_ask: false, ..plugin_look(ScriptState::Outdated, &["DAWmate.clap"]) };
        let row = plugin_row(Some(&no_ask));
        assert_eq!((row.install, row.take_out), ("", false));
        // Not Windows: no Common Files\CLAP.
        let elsewhere = PluginLook { folder: None, ..plugin_look(ScriptState::NotInstalled, &[]) };
        let row = plugin_row(Some(&elsewhere));
        assert_eq!((row.status.state.as_str(), row.install, row.take_out), ("Only on Windows", "", false));
    }

    #[test]
    fn the_plugins_take_out_names_each_file_and_spares_a_test_plugin() {
        let ask = plugin_take_out_ask(&[PathBuf::from(r"C:\CLAP\DAWmate.clap")], false);
        assert!(
            ask.starts_with(r"Take the DAWmate plugin out? Only the app's own file goes: C:\CLAP\DAWmate.clap."),
            "{ask}"
        );
        assert!(ask.contains("A test plugin and every other plugin there stay"), "{ask}");
        assert!(ask.contains("Windows then asks"), "{ask}");
        // On a Mac nothing asks first.
        let ask = plugin_take_out_ask(&[PathBuf::from("/Users/a/Library/Audio/Plug-Ins/CLAP/DAWmate.clap")], true);
        assert!(!ask.contains("Windows"), "{ask}");
    }
}
