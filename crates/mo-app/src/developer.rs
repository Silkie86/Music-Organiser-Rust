//! Whether this is Solomon's own copy of the app or a beta tester's (27 Nov 2026). Solomon's shows Settings ›
//! Developer (the beta checklist, the self-check, where the logs are, the made-up activity card); a tester's hides it,
//! along with the daily self-check that marks that checklist.
//!
//! Testers only get the release workflow's build (it sets `MO_RELEASE` when it builds, on every system). Any other
//! build (the launcher's, cargo's) is Solomon's, and it keeps the `developer` setting in the data folder, so his
//! copy of a release, which shares that data folder, shows the tab too. Copying or moving a release's .exe changes
//! nothing: it's still a release build.

use std::sync::OnceLock;

/// The setting that says this data folder is Solomon's: "1" once a build of his own has run on it.
pub const SETTING_KEY: &str = "developer";

/// Whether this is the release workflow's build, the one testers get.
pub const RELEASE_BUILD: bool = !env!("MO_RELEASE").is_empty();

static ON: OnceLock<bool> = OnceLock::new();

/// Whether the Developer parts show, from whether this is a release build and the `developer` setting.
pub fn decide(release_build: bool, saved: Option<&str>) -> bool {
    !release_build || saved == Some("1")
}

/// Whether a run should keep the `developer` setting now: a build of Solomon's own on a data folder without it.
pub fn keeps_setting(release_build: bool, saved: Option<&str>) -> bool {
    !release_build && saved != Some("1")
}

/// Fixes the answer for this run, once, at the start. Later calls change nothing.
pub fn set(on: bool) {
    let _ = ON.set(on);
}

/// Whether the Developer parts show. Before the start has decided (tests, the screenshots) they do.
pub fn on() -> bool {
    ON.get().copied().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_release_build_without_the_setting_is_a_testers() {
        // A build of Solomon's own: always his, and it keeps the setting for his copy of a release.
        assert!(decide(false, None));
        assert!(keeps_setting(false, None));
        assert!(!keeps_setting(false, Some("1")));
        // His copy of a release, on the data folder his own build has marked.
        assert!(decide(true, Some("1")));
        assert!(!keeps_setting(true, Some("1")));
        // A tester's: a release build on a data folder none of his builds has run on.
        assert!(!decide(true, None));
        assert!(!decide(true, Some("0")));
        assert!(!keeps_setting(true, None));
    }

    #[test]
    fn developer_is_the_last_tab_so_the_others_keep_their_places() {
        use crate::settings::Tab;
        assert_eq!(Tab::ALL.last(), Some(&Tab::Developer));
        assert!(!Tab::ALL[..4].contains(&Tab::Developer));
    }
}
