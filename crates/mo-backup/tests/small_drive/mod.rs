//! A real little drive for the tests (Linux only: a piece of memory mounted as one), so a full drive and one that's
//! pulled out are the system's own, not made up. Where it can't be mounted (another system, no rights to), there's none
//! and the test says it skipped.

use std::path::{Path, PathBuf};
use std::process::Command;

pub struct SmallDrive {
    pub at: PathBuf,
    sudo: bool,
}

fn quiet(sudo: bool, args: &[&std::ffi::OsStr]) -> bool {
    let mut command = if sudo { Command::new("sudo") } else { Command::new(args[0]) };
    if sudo {
        command.arg("-n").arg(args[0]);
    }
    command.args(&args[1..]).output().is_ok_and(|o| o.status.success())
}

impl SmallDrive {
    /// Mounts a drive of `kib` KB at `at` (a folder made for it).
    pub fn mount(at: &Path, kib: u64) -> Option<SmallDrive> {
        if !cfg!(target_os = "linux") {
            eprintln!("skipped: no small drive on this system");
            return None;
        }
        // Left by a test that was cut off.
        for sudo in [false, true] {
            quiet(sudo, &["umount".as_ref(), "-l".as_ref(), at.as_os_str()]);
        }
        std::fs::create_dir_all(at).ok()?;
        let size = format!("size={kib}k,mode=1777");
        for sudo in [false, true] {
            let args: [&std::ffi::OsStr; 7] = [
                "mount".as_ref(),
                "-t".as_ref(),
                "tmpfs".as_ref(),
                "-o".as_ref(),
                size.as_ref(),
                "tmpfs".as_ref(),
                at.as_os_str(),
            ];
            if quiet(sudo, &args) {
                return Some(SmallDrive { at: at.to_path_buf(), sudo });
            }
        }
        eprintln!("skipped: a small drive can't be mounted here");
        None
    }

    /// Pulls it out, while files on it may still be open.
    #[allow(dead_code)]
    pub fn pull_out(&self) {
        assert!(quiet(self.sudo, &["umount".as_ref(), "-l".as_ref(), self.at.as_os_str()]));
    }
}

impl Drop for SmallDrive {
    fn drop(&mut self) {
        quiet(self.sudo, &["umount".as_ref(), "-l".as_ref(), self.at.as_os_str()]);
    }
}
