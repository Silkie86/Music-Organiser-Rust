//! Puts plain data on the Backup page: what `mo_app::backup` worked out, turned into the page's own lines. `mo-screens`
//! draws made-up data the same way. A list whose lines are the same as before is changed line by line, so it keeps its
//! place and nothing blinks.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mo_app::backup::{
    self, FORMATS, FilesCard, Format, HOW_MUCH, NotGoing, Overview, Row, RowMark, RowState, Settings, SongList,
    SongState, SongView, State, Tone, level_index, no_songs, short_place, thousands,
};
use mo_app::backup_gone::Warning;
use mo_app::backup_older;
use mo_app::shortcuts::{Shortcuts, what_of};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::RowOf;
use crate::{
    ActionKey, AppWindow, BackupData, BackupFile, BackupRow, BackupSongLine, BackupTop, GoneLine, LeftOutLine, MenuItem,
};

/// Makes `shown` say `now`: only the lines that differ change when there are as many as before.
pub(super) fn put<T: Clone + PartialEq + 'static>(shown: &ModelRc<T>, now: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    match shown.as_any().downcast_ref::<VecModel<T>>() {
        Some(model) if model.row_count() == now.len() => {
            for (i, line) in now.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&line) {
                    model.set_row_data(i, line);
                }
            }
        }
        Some(model) => model.set_vec(now),
        None => set(ModelRc::new(VecModel::from(now))),
    }
}

/// The lines of what goes by folder, each with what it's about: the folders on the list, then the ones outside it under
/// their heading.
pub(super) fn row_list(overview: &Overview) -> Vec<(RowOf, BackupRow)> {
    // What's new, and what's all there, isn't known of a drive that's not plugged in, or a folder that's gone.
    let away = matches!(overview.status.state, State::NotThere | State::FolderGone);
    let line = |kind: i32, r: &Row| BackupRow {
        kind,
        path: r.path.as_str().into(),
        on: r.on,
        mode: r.mode.min(1) as i32,
        size: r.size.as_str().into(),
        fresh: if away { SharedString::new() } else { r.new.as_str().into() },
        state: match r.state {
            _ if away => 0,
            RowState::Nothing => 0,
            RowState::Waiting => 1,
            RowState::Copying => 2,
            RowState::Done => 3,
        },
        part: r.part,
        there: r.all_there && !away,
        note: r.note.as_str().into(),
        mark: match r.mark {
            RowMark::None => 0,
            RowMark::Unplugged => 1,
            RowMark::SameDrive => 2,
            RowMark::InBackup => 3,
        },
        tip: r.tip.as_str().into(),
        forget: r.can_forget,
    };
    let mut rows: Vec<(RowOf, BackupRow)> =
        overview.folders.iter().enumerate().map(|(i, r)| (RowOf::Folder(i), line(0, r))).collect();
    if !overview.outside.is_empty() {
        rows.push((RowOf::Heading, BackupRow { kind: 1, ..BackupRow::default() }));
        rows.extend(overview.outside.iter().map(|r| (RowOf::Outside(PathBuf::from(&r.path)), line(2, r))));
    }
    rows
}

/// Puts the top card, the folders and what's left out on the page. `busy` is what else keeps the backup drive busy (an
/// older version being removed, a song being got back), and `lists_trouble` whether there's a list of what the last run
/// couldn't take.
pub fn show_overview(
    app: &AppWindow,
    overview: &Overview,
    settings: &Settings,
    busy: Option<&str>,
    lists_trouble: bool,
) {
    let data = app.global::<BackupData>();
    let s = &overview.status;
    let running = s.state == State::Running;
    let place = settings.drive.as_deref();
    let away = s.state == State::NotThere;
    let top = BackupTop {
        sign: s.lamp.sign.into(),
        tone: match s.lamp.tone {
            Tone::Quiet => 0,
            Tone::Good => 1,
            Tone::Working => 2,
            Tone::Care => 3,
            Tone::Wrong => 4,
        },
        head: s.head.as_str().into(),
        line: s.line.as_str().into(),
        stays_out: s.stays_out.as_str().into(),
        trouble: s.trouble.as_str().into(),
        lists_new: s.state == State::New && !s.right.number.is_empty(),
        lists_trouble: lists_trouble && !running,
        done: s.bar.done,
        coming: s.bar.new,
        over: s.bar.short,
        left_number: s.left.number.as_str().into(),
        left_words: s.left.words.as_str().into(),
        right_number: s.right.number.as_str().into(),
        right_words: s.right.words.as_str().into(),
        free: s.free.as_str().into(),
        place: place.map(|p| p.display().to_string()).unwrap_or_default().into(),
        short_place: place.map(short_place).unwrap_or_default().into(),
        away,
        lost: s.state == State::FolderGone,
        running,
        no_room: s.state == State::NoRoom,
        can_run: s.can_run && busy.is_none(),
        why_not: busy.unwrap_or(&s.why_not).into(),
    };
    if data.get_top() != top {
        data.set_top(top);
    }
    put(&data.get_rows(), row_list(overview).into_iter().map(|(_, row)| row).collect(), |m| data.set_rows(m));
    data.set_total(overview.total.as_str().into());
    data.set_updating(overview.updating);
    let left_out = overview
        .left_out
        .iter()
        .map(|l| LeftOutLine {
            title: l.title.as_str().into(),
            note: l.note.as_str().into(),
            size: l.size.as_str().into(),
        })
        .collect();
    put(&data.get_left_out(), left_out, |m| data.set_left_out(m));
}

/// Puts How much and Format on the page.
pub fn show_choices(app: &AppWindow, settings: &Settings) {
    let data = app.global::<BackupData>();
    data.set_level(level_index(settings.level) as i32);
    data.set_level_tip(HOW_MUCH.into());
    data.set_format(i32::from(settings.format == Format::Zips));
    data.set_format_tip(FORMATS.into());
}

/// What the Older versions card shows: its words, the question being asked (or none), the last removal's line, whether
/// they can be removed now, and how far a removal is that's going.
pub struct OlderCard {
    pub lines: backup_older::Lines,
    pub ask: String,
    pub done: String,
    pub ready: bool,
    pub removing: Option<(String, f32)>,
}

/// Puts the Older versions card's words on the page.
pub fn show_older(app: &AppWindow, card: OlderCard) {
    let data = app.global::<BackupData>();
    data.set_older_size(card.lines.size.into());
    data.set_older_count(card.lines.count.into());
    data.set_older_note(card.lines.note.into());
    data.set_older_tip(card.lines.tip.into());
    let choices: Vec<MenuItem> = card
        .lines
        .choices
        .into_iter()
        .map(|c| MenuItem { what: c.what.into(), key: SharedString::new(), id: c.id.into(), enabled: c.enabled })
        .collect();
    put(&data.get_older_choices(), choices, |m| data.set_older_choices(m));
    data.set_older_ask(card.ask.into());
    data.set_older_done(card.done.into());
    data.set_older_ready(card.ready);
    let (line, part) = card.removing.unwrap_or_default();
    show_removing(app, &line, part);
}

/// Puts how far a removal of older versions is on the page.
pub fn show_removing(app: &AppWindow, line: &str, part: f32) {
    let data = app.global::<BackupData>();
    data.set_older_busy(line.into());
    data.set_older_part(part);
}

/// Puts the warning about files gone from your folders on the page (an empty one hides the strip).
pub fn show_gone(app: &AppWindow, warning: &Warning) {
    let data = app.global::<BackupData>();
    data.set_gone_line(warning.line.as_str().into());
    data.set_gone_quiet(warning.quiet);
    data.set_gone_note(warning.note.as_str().into());
    let lines: Vec<GoneLine> =
        warning.lines.iter().map(|l| GoneLine { was: l.was.as_str().into(), note: l.note.as_str().into() }).collect();
    data.set_gone(ModelRc::new(VecModel::from(lines)));
}

/// Puts the files behind a count on the page.
pub fn show_files(app: &AppWindow, card: &FilesCard) {
    let data = app.global::<BackupData>();
    // Another list starts at its top; the same one made again keeps its place.
    if data.get_files_title() != card.title.as_str() {
        data.set_files_y(0.0);
        data.set_files(ModelRc::new(VecModel::default()));
    }
    data.set_files_title(card.title.as_str().into());
    data.set_files_line(card.line.as_str().into());
    data.set_files_more(card.more.as_str().into());
    let files = card
        .rows
        .iter()
        .map(|f| BackupFile {
            name: f.name.as_str().into(),
            note: f.note.as_str().into(),
            size: f.size.as_str().into(),
            tip: "Show it in its folder".into(),
        })
        .collect();
    put(&data.get_files(), files, |m| data.set_files(m));
}

/// The song list's songs as last put on the page, by id, and the lines it shows them with.
type SongLines = (Vec<u64>, Rc<VecModel<BackupSongLine>>);

thread_local! {
    static SONG_LINES: RefCell<Option<SongLines>> = const { RefCell::new(None) };
}

/// Puts the song list on the page. The same songs in the same order as before are changed line by line (a tick, a
/// size); any other list is put in whole, and stays where it was turned to.
pub fn show_songs(app: &AppWindow, list: &SongList, view: &SongView, state: State) {
    let data = app.global::<BackupData>();
    data.set_songs_only_off(view.only_off);
    data.set_songs_only_new(view.only_new);
    data.set_songs_only_gone(view.only_gone);
    data.set_songs_sort(view.order.column().into());
    data.set_songs_reversed(view.reversed);
    data.set_songs_all_on(list.all_on);
    data.set_songs_some_on(list.some_on);
    data.set_songs_new(i32::try_from(list.new_saves).unwrap_or(i32::MAX));
    data.set_songs_off(i32::try_from(list.left_out).unwrap_or(i32::MAX));
    data.set_songs_gone(i32::try_from(list.gone).unwrap_or(i32::MAX));
    data.set_songs_none(no_songs(list, state).into());
    let hint = match list.of {
        0 => "Search songs".to_owned(),
        1 => "Search 1 song".to_owned(),
        n => format!("Search {} songs", thousands(n)),
    };
    data.set_songs_hint(hint.into());
    let line = |r: &backup::SongRow| BackupSongLine {
        title: r.title.as_str().into(),
        saved: r.saved.as_str().into(),
        size: r.size.as_str().into(),
        on: r.on,
        always: r.always,
        state: match r.state {
            SongState::NewSave => 1,
            SongState::BackedUp => 2,
            SongState::Off | SongState::Unknown => 0,
        },
        held: r.held.map_or("", NotGoing::words).into(),
        held_tip: r.held.map_or("", NotGoing::tip).into(),
    };
    let ids: Vec<u64> = list.rows.iter().map(|r| r.id).collect();
    SONG_LINES.with(|kept| {
        let mut kept = kept.borrow_mut();
        match kept.as_mut() {
            Some((was, model)) if *was == ids => {
                for (i, r) in list.rows.iter().enumerate() {
                    let new = line(r);
                    if model.row_data(i).as_ref() != Some(&new) {
                        model.set_row_data(i, new);
                    }
                }
            }
            Some((was, model)) => {
                model.set_vec(list.rows.iter().map(line).collect::<Vec<_>>());
                *was = ids;
            }
            None => {
                let model = Rc::new(VecModel::from(list.rows.iter().map(line).collect::<Vec<_>>()));
                *kept = Some((ids, model));
            }
        }
        if let Some((_, model)) = kept.as_ref() {
            data.set_songs(ModelRc::from(Rc::clone(model)));
        }
    });
}

/// The page's buttons' tooltips and its menus, with each one's key, from the one shortcut list (rule 15).
pub fn show_keys(app: &AppWindow, shortcuts: &Shortcuts) {
    let data = app.global::<BackupData>();
    let action = |id: &str| ActionKey { what: what_of(id).into(), key: shortcuts.shown_key(id).into() };
    data.set_run_key(action("backup.now"));
    data.set_stop_key(action("backup.stop"));
    data.set_reveal_key(action("backup.reveal"));
    data.set_pick_key(action("backup.pickDrive"));
    data.set_older_reveal_key(action("backup.olderReveal"));
    data.set_get_back_key(action("backup.getBack"));
    let views = ["backup.folders", "backup.songs"].map(|id| SharedString::from(shortcuts.shown_key(id)));
    data.set_view_keys(ModelRc::new(VecModel::from(views.to_vec())));
    let item = |id: &str, what: &str| MenuItem {
        what: what.into(),
        key: shortcuts.shown_key(id).into(),
        id: id.into(),
        enabled: true,
    };
    data.set_drive_menu(ModelRc::new(VecModel::from(vec![
        item("backup.pickDrive", "Pick another drive or folder…"),
        item("backup.look", "Look again"),
    ])));
    data.set_add_menu(ModelRc::new(VecModel::from(vec![
        item("backup.addFound", "My DAW and sample folders"),
        item("backup.addFolder", "Pick a folder…"),
    ])));
}

/// A folder as the page shows it before a name in it: with its slash.
pub(super) fn with_slash(folder: &Path) -> String {
    let text = folder.display().to_string();
    let slash = if text.contains('\\') { '\\' } else { std::path::MAIN_SEPARATOR };
    if text.ends_with(slash) { text } else { format!("{text}{slash}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_as_long_as_before_is_changed_in_place() {
        let shown = ModelRc::new(VecModel::from(vec![1, 2, 3]));
        put(&shown, vec![1, 5, 3], |_| panic!("the same list, not a new one"));
        assert_eq!(shown.iter().collect::<Vec<_>>(), [1, 5, 3]);
        put(&shown, vec![9], |_| panic!("the same list, not a new one"));
        assert_eq!(shown.iter().collect::<Vec<_>>(), [9]);
    }

    #[test]
    fn a_drive_that_isnt_there_says_nothing_of_whats_new() {
        let (_, mut overview) = super::super::sample(super::super::Sample::AtRest);
        let lines = row_list(&overview);
        assert_eq!(lines[0].1.fresh, "+0.6 GB");
        assert_eq!((lines[5].0.clone(), lines[5].1.kind), (RowOf::Heading, 1));
        assert!(matches!(&lines[6].0, RowOf::Outside(p) if p == Path::new(r"I:\Splice\Samples")));
        for state in [State::NotThere, State::FolderGone] {
            overview.status.state = state;
            assert!(row_list(&overview).iter().all(|(_, r)| r.fresh.is_empty() && !r.there && r.state == 0));
        }
    }

    #[test]
    fn a_folder_ends_in_one_slash() {
        assert_eq!(with_slash(Path::new(r"K:\Projects")), r"K:\Projects\");
        assert_eq!(with_slash(Path::new(r"K:\")), r"K:\");
    }
}
