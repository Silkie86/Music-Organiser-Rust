//! The room left on the backup drive, so a run on a drive that's too small stops before it's quite full: it always
//! keeps enough for the backup's own record, and never begins a file that can't fit (Solomon, 22 Dec 2026: a small
//! drive gets the songs first and is told what didn't fit, instead of being refused).
//!
//! The drive is asked before each file, as other programs may be writing to it too. One that can't say how much room it
//! has is simply written to until it says it's full, as every drive was before.

use std::error::Error;
use std::fmt;
use std::io;
use std::sync::{Mutex, PoisonError};

use zip::result::ZipError;

/// Asks how much room the drive has left, in bytes; `None` when it can't be told.
type Free<'a> = Box<dyn Fn() -> Option<u64> + Sync + 'a>;

/// The room a run may use on the backup drive.
pub struct Room<'a> {
    free: Free<'a>,
    /// Left free, whatever happens.
    leave: u64,
    /// Bytes promised to the files being copied now that aren't written yet.
    promised: Mutex<u64>,
}

impl<'a> Room<'a> {
    /// `free` says how much room the drive has now; `leave` bytes of it are never used.
    pub fn new(leave: u64, free: impl Fn() -> Option<u64> + Sync + 'a) -> Room<'a> {
        Room { free: Box::new(free), leave, promised: Mutex::new(0) }
    }

    /// How many bytes may be written now, keeping `also` bytes free beside what's always left (`None`: not known).
    pub(crate) fn left(&self, also: u64) -> Option<u64> {
        let promised = *self.promised.lock().unwrap_or_else(PoisonError::into_inner);
        Some((self.free)()?.saturating_sub(promised).saturating_sub(self.leave).saturating_sub(also))
    }

    /// Promises a file its room, before it's begun. An error ([`is_no_room`]) when it doesn't fit.
    pub(crate) fn promise(&self, bytes: u64, also: u64) -> io::Result<Promise<'_>> {
        // Asked and promised in one go, so two files at once never both get the last of it.
        let mut promised = self.promised.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(free) = (self.free)() {
            let left = free.saturating_sub(*promised).saturating_sub(self.leave).saturating_sub(also);
            if bytes > left {
                return Err(no_room());
            }
        }
        *promised = promised.saturating_add(bytes);
        Ok(Promise { room: self, bytes })
    }
}

/// Room kept for a file while it's being written; what isn't used is given back when this is dropped.
pub(crate) struct Promise<'a> {
    room: &'a Room<'a>,
    bytes: u64,
}

impl Promise<'_> {
    /// This much of it is written, so the drive counts it as used from now on.
    pub(crate) fn wrote(&mut self, bytes: u64) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        let mut promised = self.room.promised.lock().unwrap_or_else(PoisonError::into_inner);
        *promised = promised.saturating_sub(bytes);
    }
}

impl Drop for Promise<'_> {
    fn drop(&mut self) {
        self.wrote(self.bytes);
    }
}

/// Why a file isn't begun: it wouldn't leave the room that's kept free.
#[derive(Debug)]
struct NoRoom;

impl fmt::Display for NoRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Not enough room on the backup drive")
    }
}

impl Error for NoRoom {}

/// The error of something that doesn't fit: of the same kind as the system's own "drive full".
pub(crate) fn no_room() -> io::Error {
    io::Error::new(io::ErrorKind::StorageFull, NoRoom)
}

/// Whether this is [`no_room`]'s, however the zip writer wrapped it, and not the system's "drive full" (which a FAT32
/// drive also says of any file over 4 GB, with plenty of room left).
pub(crate) fn is_no_room(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| {
        inner.is::<NoRoom>()
            || inner.downcast_ref::<io::Error>().is_some_and(is_no_room)
            || matches!(inner.downcast_ref::<ZipError>(), Some(ZipError::Io(e)) if is_no_room(e))
    })
}

/// Writes to a file, but no more than the room there was when it began.
pub(crate) struct Within<W> {
    to: W,
    left: u64,
}

impl<W> Within<W> {
    /// `left`: how much may be written; `None` when it isn't known.
    pub(crate) fn new(to: W, left: Option<u64>) -> Within<W> {
        Within { to, left: left.unwrap_or(u64::MAX) }
    }

    pub(crate) fn into_inner(self) -> W {
        self.to
    }
}

impl<W: io::Write> io::Write for Within<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.left {
            return Err(no_room());
        }
        let n = self.to.write(buf)?;
        self.left = self.left.saturating_sub(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

impl<W: io::Seek> io::Seek for Within<W> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.to.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn files_at_once_never_share_the_last_of_the_room() {
        let free = AtomicU64::new(100);
        let room = Room::new(10, || Some(free.load(Ordering::Relaxed)));
        let mut a = room.promise(50, 0).unwrap();
        assert!(is_no_room(&room.promise(41, 0).err().unwrap()), "50 are promised and 10 always stay free");
        assert!(room.promise(40, 1).is_err(), "nor what else has to stay free");
        // Written: the drive counts it now, and it isn't counted twice.
        a.wrote(50);
        free.store(50, Ordering::Relaxed);
        let b = room.promise(40, 0).unwrap();
        assert_eq!(room.left(0), Some(0));
        drop((a, b));
        assert_eq!(room.left(0), Some(40), "given back");
        // A drive that can't say is only written to until it says it's full.
        assert!(Room::new(10, || None).promise(u64::MAX, 0).is_ok());
    }

    #[test]
    fn too_much_written_is_told_from_the_systems_drive_full() {
        let mut out = Within::new(Vec::new(), Some(4));
        out.write_all(b"1234").unwrap();
        let e = out.write_all(b"5").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        assert!(is_no_room(&e) && is_no_room(&io::Error::from(ZipError::Io(e))));
        assert!(!is_no_room(&io::Error::from(io::ErrorKind::StorageFull)));
        assert_eq!(out.into_inner(), b"1234");
    }
}
