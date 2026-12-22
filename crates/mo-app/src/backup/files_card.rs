//! The files behind a count on the Backup page (BK-14): click one of the Left out lines, "337 new files" or what the last
//! backup couldn't do, and they're listed, the biggest first. A list goes over every file there is, so make it off the
//! window's thread.

use std::path::{Path, PathBuf};

use mo_space::size::size_text;

use super::{Choices, FileLine, LeftOutWords, News, Prepared, Problem, Settings, left_out_files, new_files, thousands};
use crate::songs::plural;

/// The most files a list shows: there can be 100,000, and the biggest are the ones you'd look for.
pub const MOST_FILES: usize = 1000;

/// One file of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub name: String,
    /// The folder it's in; for one that couldn't be backed up, why.
    pub note: String,
    /// Its size, or empty.
    pub size: String,
    pub path: PathBuf,
}

/// The list, on a card of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesCard {
    /// "Big unused sounds".
    pub title: String,
    /// "Big sound no project uses · 214 files · 3.1 GB".
    pub line: String,
    pub rows: Vec<FileRow>,
    /// "and 1,204 more", when not all of them are listed.
    pub more: String,
}

fn name_and_folder(path: &Path) -> (String, String) {
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    (name, path.parent().map(|f| f.display().to_string()).unwrap_or_default())
}

fn more(listed: usize, of: usize) -> String {
    if of > listed { format!("and {} more", thousands(of - listed)) } else { String::new() }
}

fn card(title: &str, line: String, (files, of): (Vec<FileLine>, usize)) -> FilesCard {
    let rows: Vec<FileRow> = files
        .into_iter()
        .map(|f| {
            let (name, note) = name_and_folder(&f.path);
            let size = if f.bytes == 0 { String::new() } else { size_text(f.bytes) };
            FileRow { name, note, size, path: f.path }
        })
        .collect();
    FilesCard { title: title.to_owned(), line, more: more(rows.len(), of), rows }
}

impl FilesCard {
    /// What's left out for one reason: `words` are its line's.
    pub fn left_out(prepared: &Prepared, settings: &Settings, words: &LeftOutWords) -> FilesCard {
        let line = if words.size.is_empty() { words.note.clone() } else { format!("{} · {}", words.note, words.size) };
        card(&words.title, line, left_out_files(prepared, settings, words.why, MOST_FILES))
    }

    /// What's new since the last backup.
    pub fn new_since(prepared: &Prepared, settings: &Settings, news: &News) -> FilesCard {
        let files = new_files(prepared, settings, news, MOST_FILES);
        let choices = Choices::of(prepared, settings);
        match choices.going().filter(|&i| news.is_new(i) && news.has(i)).count() {
            0 => card("New files", format!("{} not on the backup yet", plural(files.1, "file")), files),
            again => {
                let line = format!(
                    "{} · {} of them on the backup in the other format",
                    plural(files.1, "file"),
                    if again == files.1 { "all".to_owned() } else { thousands(again) }
                );
                card("Files to copy", line, files)
            }
        }
    }

    /// What the last backup couldn't take: the first of them, and how many there were in all.
    pub fn couldnt_go(problems: &[Problem], of: usize) -> FilesCard {
        let rows: Vec<FileRow> = problems
            .iter()
            .map(|p| {
                let (name, _) = name_and_folder(&p.path);
                FileRow { name, note: p.why.clone(), size: String::new(), path: p.path.clone() }
            })
            .collect();
        FilesCard {
            title: "Couldn't be backed up".to_owned(),
            line: format!("{} · the next backup tries again", plural(of, "file")),
            more: more(rows.len(), of),
            rows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_couldnt_go_says_why_and_how_many_more() {
        let problem = |n: usize| Problem { path: PathBuf::from(format!("/music/{n}.wav")), why: "In use".to_owned() };
        let two = [problem(1), problem(2)];
        let card = FilesCard::couldnt_go(&two, 2);
        assert_eq!((card.line.as_str(), card.more.as_str()), ("2 files · the next backup tries again", ""));
        assert_eq!((card.rows[0].name.as_str(), card.rows[0].note.as_str()), ("1.wav", "In use"));
        assert_eq!(FilesCard::couldnt_go(&two, 1206).more, "and 1,204 more");
    }
}
