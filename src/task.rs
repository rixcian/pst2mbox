//! Complete operations for the desktop app: convert a PST into Thunderbird or into a new directory.
//!
//! Either everything succeeds, or nothing is left behind.

use crate::convert::{convert, Folder, Log, Monitor, Options, Summary};
use crate::thunderbird::{free_space, Import};
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

/// Never fill the drive completely: other programs need some space too
pub const RESERVE: u64 = 1 << 30;

pub enum Target {
    Thunderbird {
        profile: PathBuf,
        /// Key of the account's server
        server: String,
    },
    Files {
        /// Where to create the new directory
        parent: PathBuf,
        one_file: bool,
        attachments: bool,
    },
}

pub struct Outcome {
    pub summary: Summary,
    /// The folder in Thunderbird, or the path of the new directory
    pub place: String,
}

pub fn run(mut options: Options, target: &Target, monitor: &Monitor) -> Result<Outcome> {
    match target {
        Target::Thunderbird { profile, server } => {
            options.mozilla_status = true;
            let import = Import::begin(profile, server)?;
            let summary = guarded(&options, import.dir(), monitor, &|f| import.files(f))?;
            let place = import.commit(summary.written)?;
            Ok(Outcome { summary, place })
        }
        Target::Files { parent, one_file, attachments } => {
            let stem = options.input.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let dir = NewDir::create(parent, &format!("{stem} mbox"))?;
            options.attachments_dir = attachments.then(|| dir.tmp.join("attachments"));
            let summary = guarded(&options, &dir.tmp, monitor, &|folders| {
                Ok(if *one_file {
                    vec![dir.tmp.join(format!("{stem}.mbox")); folders.len().max(1)]
                } else {
                    let names: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
                    let names = crate::output::unique_names(&names, "Inbox");
                    names.into_iter().map(|n| dir.tmp.join(format!("{n}.mbox"))).collect()
                })
            })?;
            remove_empty(&dir.tmp).context("cannot remove empty files")?;
            let place = dir.finish()?;
            Ok(Outcome { summary, place })
        }
    }
}

/// Convert, but stop before the drive is full.
fn guarded(
    options: &Options,
    dir: &Path,
    monitor: &Monitor,
    place: &dyn Fn(&[Folder]) -> Result<Vec<PathBuf>>,
) -> Result<Summary> {
    let (finished, full) = (AtomicBool::new(false), AtomicBool::new(false));
    let low = || free_space(dir).is_some_and(|free| free < RESERVE);
    ensure!(!low(), "the drive is almost full");
    let result = std::thread::scope(|s| {
        let guard = s.spawn(|| {
            while !finished.load(Acquire) {
                if low() {
                    full.store(true, Release);
                    monitor.cancel();
                }
                std::thread::park_timeout(Duration::from_millis(250));
            }
        });
        let result = convert(options, monitor, &|_: Log| {}, Some(place));
        finished.store(true, Release);
        guard.thread().unpark();
        result
    });
    if full.load(Acquire) {
        bail!("the drive is almost full");
    }
    let summary = result?;
    // Cancelled during the very last messages
    ensure!(!monitor.is_cancelled(), "cancelled");
    ensure!(summary.converted > 0, "there are no emails in this period");
    Ok(summary)
}

/// With a date filter, some folders may have no matching mail.
fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.metadata()?.len() == 0 {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// A directory which gets its final name once it is complete, and is removed otherwise
struct NewDir {
    tmp: PathBuf,
    path: PathBuf,
}

impl NewDir {
    fn create(parent: &Path, name: &str) -> Result<Self> {
        for n in 1.. {
            let name = if n == 1 { name.to_owned() } else { format!("{name} {n}") };
            let (path, tmp) = (parent.join(&name), parent.join(format!("{name}.partial")));
            if path.symlink_metadata().is_ok() {
                continue;
            }
            match fs::create_dir(&tmp) {
                Ok(()) => return Ok(NewDir { tmp, path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("cannot write to '{}'", parent.display())),
            }
        }
        unreachable!()
    }

    fn finish(self) -> Result<String> {
        ensure!(self.path.symlink_metadata().is_err(), "'{}' has been created meanwhile", self.path.display());
        fs::rename(&self.tmp, &self.path).with_context(|| format!("cannot create '{}'", self.path.display()))?;
        Ok(self.path.to_string_lossy().into_owned())
    }
}

impl Drop for NewDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.tmp);
    }
}
