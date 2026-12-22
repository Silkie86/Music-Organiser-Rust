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
        // A folder outside the list that's off: nothing from it goes, whichever song uses it (as with a folder on the
        // list, #823). What only songs you unticked use stays out because of that, so what's left here is what the songs
        // that go miss.
        let off: Vec<bool> = prepared.outside.iter().map(|f| !settings.outside_on(f)).collect();
        if off.contains(&true) {
            for (i, out) in out.iter_mut().enumerate().filter(|(_, out)| out.is_none()) {
                if prepared.outside_of(i).is_some_and(|n| off[n]) {
                    *out = Some(LeftOut::FolderOff);
                }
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

/// What your choices say of any path: the nearest folder on the list decides, then the folders outside it.
pub fn listed(settings: &Settings, prepared: &Prepared) -> Listed {
    // Those you chose about that nothing's used from now, too: what the backup keeps of them isn't gone.
    let chosen = settings.outside.iter().map(|(p, on)| (p.as_path(), *on));
    let met = prepared.outside.iter().map(|f| (f.path.as_path(), settings.outside_on(f)));
    Listed::new(&settings.folders).with_outside(chosen.chain(met))
}

/// Whether a song goes to the backup, whatever says so: its tick, or its newest save lying in a Whole folder, all of
/// which always goes (BK-15).
pub fn song_goes(settings: &Settings, id: u64, newest_save: &Path) -> bool {
    settings.song_on(id) || Listed::new(&settings.folders).whole(newest_save)
}
