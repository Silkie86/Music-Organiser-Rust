//! Your ticks (which songs go, which folders outside the list) laid over a plan. The plan isn't made again for a tick,
//! nor copied: each of its files is only asked whether it goes, so a tick shows at once however big the plan is.

use std::collections::BTreeSet;
use std::path::Path;

use mo_backup::plan::{LeftOut, Listed};

use super::{Owned, Prepared, Settings};

/// Which of a plan's files your ticks leave out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    /// By place in the plan's `copy`: why it stays out, or `None` when it goes.
    out: Vec<Option<LeftOut>>,
}

impl Choices {
    pub fn of(prepared: &Prepared, settings: &Settings) -> Choices {
        let mut out = vec![None; prepared.plan.copy.len()];
        for group in prepared.owned.iter().filter(|g| all_unticked(g, &settings.skip_songs)) {
            for &i in &group.files {
                out[i] = Some(LeftOut::SongOff);
            }
        }
        Choices { out }
    }

    /// Whether the file at this place in the plan goes.
    pub fn goes(&self, i: usize) -> bool {
        self.out.get(i).is_some_and(Option::is_none)
    }

    /// Why the file at this place in the plan stays out; `None` when it goes.
    pub fn why(&self, i: usize) -> Option<LeftOut> {
        self.out.get(i).copied().flatten()
    }

    /// The places in the plan of the files that go.
    pub fn going(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.out.len()).filter(|&i| self.out[i].is_none())
    }

    /// The files your ticks leave out: each one's place in the plan, and why.
    pub fn left_out(&self) -> impl Iterator<Item = (usize, LeftOut)> + '_ {
        self.out.iter().enumerate().filter_map(|(i, why)| Some((i, (*why)?)))
    }
}

/// Whether these files stay out: every song that has them is unticked.
fn all_unticked(group: &Owned, skip: &BTreeSet<u64>) -> bool {
    !skip.is_empty() && group.songs.iter().all(|id| skip.contains(id))
}

/// What your choices say of any path: the nearest folder on the list decides.
pub fn listed(settings: &Settings, _prepared: Option<&Prepared>) -> Listed {
    Listed::new(&settings.folders)
}

/// Whether a song goes to the backup, whatever says so: its tick, or its newest save lying in a Whole folder, all of
/// which always goes (BK-15).
pub fn song_goes(settings: &Settings, id: u64, newest_save: &Path) -> bool {
    settings.song_on(id) || Listed::new(&settings.folders).whole(newest_save)
}
