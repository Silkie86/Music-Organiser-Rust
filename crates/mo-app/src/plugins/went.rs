//! What the app took from where the last measure found it: a clean-up's folders, a plugin's files, a folder moved to
//! another drive. The Plugins page and Space leave it out of the sizes, but only until your plugins are measured after
//! it went: what a later measure found there is there again (installed again, say).

use chrono::{DateTime, Local, NaiveDateTime};
use mo_space::clean::{Done, Removed};

/// A path the app took something from, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Went {
    pub path: String,
    pub at: NaiveDateTime,
}

impl Went {
    /// Taken just now.
    pub fn now(path: String) -> Went {
        Went { path, at: Local::now().naive_local() }
    }

    /// What a clean-up sent, when it went.
    pub fn of(removed: &Removed) -> Went {
        let at = DateTime::from_timestamp(removed.when, 0).unwrap_or_default().with_timezone(&Local).naive_local();
        Went { path: removed.path.clone(), at }
    }

    /// Everything a clean-up sent. What went with another went inside it, so the folders sent cover it.
    pub fn all(done: &Done) -> impl Iterator<Item = Went> {
        done.removed.iter().map(Went::of)
    }
}

/// The paths of `went` to leave out of sizes `measured` then (when that measure started): those that went since. The
/// ones that went before it were gone as it looked, or were there again, and then they count (the whole-app review of
/// 22 Dec, ZB-1: a plugin installed again stayed without its files until its old ones left the bin). Never measured:
/// all of them.
pub fn since<'a>(went: impl IntoIterator<Item = &'a Went>, measured: Option<NaiveDateTime>) -> Vec<String> {
    went.into_iter().filter(|w| measured.is_none_or(|m| w.at >= m)).map(|w| w.path.clone()).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use mo_space::clean::What;
    use mo_space::plugin_space::SpaceKind;

    #[test]
    fn what_went_is_left_out_until_the_next_measure() {
        let removed = Removed {
            path: "C:/VST3/Serum.vst3".into(),
            bytes: 5,
            what: What::Plugin(SpaceKind::Program),
            real: "C:/VST3/Serum.vst3".into(),
            when: 1_790_000_000,
            bin_id: None,
            binned: None,
            binned_zone: None,
            stamp: None,
        };
        let done = Done { removed: vec![removed], ..Done::default() };
        let went: Vec<Went> = Went::all(&done).collect();
        let at = went[0].at;
        let second = chrono::TimeDelta::seconds(1);
        // Measured before it went, or in the same second: it's out, as it is when nothing was ever measured.
        for measured in [Some(at - second), Some(at), None] {
            assert_eq!(since(&went, measured), ["C:/VST3/Serum.vst3"], "{measured:?}");
        }
        assert!(since(&went, Some(at + second)).is_empty());
    }
}
