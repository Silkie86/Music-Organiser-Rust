//! What stays out of a backup that you'd think is on it: folders on the list that couldn't be read, and samples your
//! songs use from folders that aren't plugged in, that are off (those on the backup's own drive start so) or that are
//! only online. With any of it, neither the page nor a run's line says everything is on the backup.

use std::path::PathBuf;

use mo_backup::plan::LeftOut;

use super::{Choices, Prepared};
use crate::songs::plural;

/// Counted from a plan and your ticks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaysOut {
    /// Folders on the list that aren't plugged in, that couldn't be opened, and that lie inside the backup.
    pub missing: usize,
    pub unread: usize,
    pub in_backup: usize,
    /// The folders outside the list that aren't plugged in, and how many samples your songs use from each.
    pub away: Vec<(PathBuf, usize)>,
    /// Samples your songs use from folders that are off.
    pub samples: usize,
    /// The folder outside the list all of those are in, when it's one.
    pub from: Option<PathBuf>,
    /// All of them are on the backup's own drive.
    pub same_drive: bool,
    /// Files that are only online: a backup never downloads them.
    pub online: usize,
}

impl StaysOut {
    pub fn of(prepared: &Prepared, choices: &Choices) -> StaysOut {
        let mut out = StaysOut {
            missing: prepared.missing.len(),
            unread: prepared.unread,
            in_backup: prepared.in_backup.len(),
            ..StaysOut::default()
        };
        // Of each folder outside the list, and those in folders on it.
        let mut from = vec![0usize; prepared.outside.len()];
        for (i, why) in choices.left_out() {
            if why == LeftOut::FolderOff
                && let Some(n) = prepared.outside_of(i)
            {
                from[n] += 1;
            }
        }
        for (n, folder) in prepared.outside.iter().enumerate() {
            match choices.away(n) {
                (0, _) => {}
                // Plugged in, they'd stay out as well.
                (samples, true) => from[n] += samples,
                (samples, false) => out.away.push((folder.path.clone(), samples)),
            }
        }
        let mut listed = 0;
        for s in &prepared.plan.left_out {
            match s.why {
                LeftOut::FolderOff => listed += 1,
                LeftOut::OnlineOnly => out.online += 1,
                _ => {}
            }
        }
        out.samples = listed + from.iter().sum::<usize>();
        let mut off = from.iter().zip(&prepared.outside).filter(|(n, _)| **n > 0).map(|(_, f)| f);
        out.same_drive = out.samples > 0 && listed == 0 && off.clone().all(|f| f.on_backup_drive);
        out.from = match (off.next(), off.next()) {
            (Some(f), None) if listed == 0 => Some(f.path.clone()),
            _ => None,
        };
        out
    }

    /// Folders on the list nothing is known of: what's new in them can't be told.
    pub fn folders(&self) -> usize {
        self.missing + self.unread + self.in_backup
    }

    /// Something couldn't be read, so whether anything's new in it can't be told.
    pub fn any_away(&self) -> bool {
        self.folders() > 0 || !self.away.is_empty()
    }

    /// Nothing does.
    pub fn is_empty(&self) -> bool {
        !self.any_away() && self.samples == 0 && self.online == 0
    }

    /// "1 folder not plugged in", "1,240 samples in J:\samples stay out (same drive)": each in words, to go after what
    /// did go.
    pub fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        if self.missing > 0 {
            words.push(format!("{} not plugged in", plural(self.missing, "folder")));
        }
        if !self.away.is_empty() {
            let samples = plural(self.away.iter().map(|(_, n)| n).sum(), "sample");
            let place = match self.away.as_slice() {
                [(folder, _)] => folder.display().to_string(),
                many => format!("{} folders", many.len()),
            };
            words.push(format!("{samples} in {place} not plugged in"));
        }
        if self.unread > 0 {
            words.push(format!("{} couldn't be opened", plural(self.unread, "folder")));
        }
        if self.in_backup > 0 {
            let verb = if self.in_backup == 1 { "is" } else { "are" };
            words.push(format!("{} {verb} inside the backup, so not backed up", plural(self.in_backup, "folder")));
        }
        if self.samples > 0 {
            let whose = match &self.from {
                Some(folder) => format!("in {}", folder.display()),
                None => "your songs use".to_owned(),
            };
            let verb = if self.samples == 1 { "stays" } else { "stay" };
            let why = match (self.same_drive, &self.from) {
                (true, _) => "same drive",
                (false, Some(_)) => "folder off",
                (false, None) => "folders off",
            };
            words.push(format!("{} {whose} {verb} out ({why})", plural(self.samples, "sample")));
        }
        if self.online > 0 {
            let verb = if self.online == 1 { "is" } else { "are" };
            words.push(format!("{} {verb} only online", plural(self.online, "file")));
        }
        words
    }
}
