//! Backup: a lean mirror of your music (projects, the samples they use, presets, MIDI, sounds) on another drive.
//!
//! Solomon picked a mirror (31 Oct 2026): plain folders you can open in Explorer without the app, copying only what's
//! new or changed, and kept lean: big audio files no project uses stay out, and of a song's big saves only the ones
//! worth keeping go (the same rules as the Space page's Compact and Thin).
//!
//! Nothing here ever changes, moves or deletes anything in your music folders: they're only read. On the backup drive,
//! the only things ever removed are the older versions you choose to remove ([`older::remove`]), and the half-done
//! files a run that was cut off left (`parts`).
//!
//! - [`plan`]: what goes, what's left out and why, and how big each is.
//! - [`copy`]: copying it, each file under a temporary name, checked, then renamed; older versions of small files;
//!   files whose bytes are already on the backup share them.
//! - [`older`]: the older versions a backup keeps, kept for ever, and removed only when you choose.
//! - [`record`]: the backup's own record of what it holds, kept on the backup drive.
//! - [`gone`]: the files it keeps that are gone from your folders (deleted or moved), which it keeps, with a warning.
//! - `parts`: clearing away the half-done files a run that was cut off left.
//! - [`from_drive`]: reading a new copy back from the drive itself, not from the system's memory of what it just
//!   wrote, so the check finds what the drive keeps.
//! - [`pack`]: the other format, one zip per song.
//! - [`folders`]: backing up a list of folders in one go, each whole or slimmed.
//! - [`get_back`]: a song's saves on the backup, and copying one back into a new folder.
//! - [`index`]: finding a file in a long list without keeping every path twice.
//! - [`news`]: what a run would really copy, told from the backup's own lists without reading a file.
//! - [`room`]: the room on the backup drive, and what's always left free on it.
//! - [`outside`]: the folders outside the list your songs use samples from, each a row of its own.
//! - [`switch`]: after a change of format, the other format's copies go to Older versions.

mod broken;
pub mod copy;
pub mod folders;
pub mod from_drive;
pub mod get_back;
pub mod gone;
pub mod index;
pub mod news;
pub mod older;
pub mod outside;
pub mod pack;
pub(crate) mod parts;
pub mod plan;
pub mod record;
pub mod room;
pub mod switch;

/// The error a job gives back when you stop it.
pub(crate) fn stopped() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, "Stopped")
}
