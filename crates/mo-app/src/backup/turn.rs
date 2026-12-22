//! Working out what goes, one at a time: the page's plan and a run each do it, and both at once would be twice the work
//! and twice the memory, and the one done first would make the other forget the save fingerprints it had just asked for
//! (`Prints::keep`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

static WORKING_OUT: Mutex<()> = Mutex::new(());

/// How often one that waits looks whether it's its turn, or was stopped.
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// Waits until nothing else works out what goes, and keeps it so while what's given back is held. `None` once `stop` is
/// set: a plain lock would leave Stop doing nothing for as long as the other takes. Hold it only for the work itself,
/// on the thread that does it: one held while its job waits for a busy pool holds the other up just as long.
///
/// Never wait for it on a pool where the one that holds it does its work: a pool's thread that waits for a part of its
/// own work takes other jobs meanwhile, and one that then waits here waits for the work under it for ever (the review of
/// 22 Dec, FIXES2#1). So the page's plan is always made on the bulk pool, as a run waits on the copying one.
pub fn turn_to_work_out(stop: &AtomicBool) -> Option<MutexGuard<'static, ()>> {
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match WORKING_OUT.try_lock() {
            Ok(turn) => return Some(turn),
            Err(TryLockError::Poisoned(turn)) => return Some(PoisonError::into_inner(turn)),
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOOK_EVERY),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_waits_its_turn_hears_stop() {
        let (stop, go) = (AtomicBool::new(false), AtomicBool::new(false));
        let first = turn_to_work_out(&go).unwrap();
        std::thread::scope(|s| {
            let waits = s.spawn(|| turn_to_work_out(&stop).is_none());
            stop.store(true, Ordering::Relaxed);
            assert!(waits.join().unwrap(), "stopped while the first still works");
            let next = s.spawn(|| turn_to_work_out(&go).is_some());
            drop(first);
            assert!(next.join().unwrap());
        });
    }
}
