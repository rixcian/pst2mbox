//! Writes results in a fixed order although they are produced in parallel.
//!
//! Batches are numbered. A worker waits for its batch's turn only to reserve file ranges and names, then
//! writes outside the lock. The output is therefore identical for any number of threads, and since a
//! worker cannot run ahead with its next batch, memory use stays bounded.

use crate::message::sanitize;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Condvar, Mutex, MutexGuard};

#[cfg(unix)]
fn write_at(f: &File, data: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, data, offset)
}

#[cfg(windows)]
fn write_at(f: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = f.seek_write(data, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

/// The name a file has until the conversion is complete
fn partial(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(".partial");
    path.with_file_name(name)
}

/// An output file which only replaces an existing one once it is complete.
struct Target {
    path: PathBuf,
    /// Where the data goes meanwhile
    tmp: PathBuf,
    file: File,
}

impl Target {
    fn create(path: &Path, in_place: bool) -> Result<Self> {
        let tmp = if in_place { path.to_owned() } else { partial(path) };
        let file = File::create(&tmp).with_context(|| format!("cannot create '{}'", tmp.display()))?;
        Ok(Target { path: path.to_owned(), tmp, file })
    }

    fn finish(self) -> Result<()> {
        let sync = self.file.sync_all();
        drop(self.file); // Windows cannot rename over or from open files
        sync.and_then(|_| if self.tmp == self.path { Ok(()) } else { fs::rename(&self.tmp, &self.path) })
            .with_context(|| format!("cannot finish '{}'", self.path.display()))
    }
}

#[derive(Default)]
pub struct Paths {
    /// mbox file per folder index; several folders may share one
    pub mboxes: Vec<PathBuf>,
    pub csv: Option<PathBuf>,
    pub json: Option<PathBuf>,
    pub attachments: Option<PathBuf>,
    /// The caller takes care of incomplete output, so write under the final names right away
    pub in_place: bool,
}

pub struct Extracted {
    pub name: String,
    pub data: Vec<u8>,
}

/// Results of consecutive messages from one folder
#[derive(Default)]
pub struct Batch {
    pub folder: usize,
    pub mbox: Vec<u8>,
    pub csv: String,
    pub json: String,
    pub extracted: Vec<Extracted>,
    pub extracted_bytes: usize,
}

impl Batch {
    pub fn size(&self) -> usize {
        self.mbox.len() + self.extracted_bytes
    }
    fn clear(&mut self) {
        self.mbox.clear();
        self.csv.clear();
        self.json.clear();
        self.extracted.clear();
        self.extracted_bytes = 0;
    }
}

struct State {
    turn: usize,
    /// Current length of every mbox file
    lengths: Vec<u64>,
    csv: Option<(BufWriter<File>, Target)>,
    json: Option<(BufWriter<File>, Target)>,
    json_empty: bool,
    /// Attachment names in use, lowercase because of case-insensitive file systems
    names: HashSet<(usize, String)>,
    error: Option<anyhow::Error>,
}

pub struct Sink {
    state: Mutex<State>,
    turn_changed: Condvar,
    failed: AtomicBool,
    mboxes: Vec<Target>,
    /// Folder index -> index into `mboxes`
    mbox_of: Vec<usize>,
    /// Folder index -> (directory id, directory)
    dirs: Vec<(usize, PathBuf)>,
    overwrite: bool,
}

pub const CSV_HEADER: &str = "folder,subject,from,to,cc,bcc,date,message_id,attachments_count,attachments\r\n";

impl Sink {
    pub fn create(paths: &Paths, folders: &[String], overwrite: bool) -> Result<Self> {
        let mut mboxes = Vec::new();
        let mut index: HashMap<&Path, usize> = HashMap::new();
        let mut mbox_of = Vec::new();
        for p in &paths.mboxes {
            let i = match index.get(p.as_path()) {
                Some(&i) => i,
                None => {
                    mboxes.push(Target::create(p, paths.in_place)?);
                    index.insert(p, mboxes.len() - 1);
                    mboxes.len() - 1
                }
            };
            mbox_of.push(i);
        }
        let table = |path: &Option<PathBuf>, start: &str| -> Result<_> {
            let Some(p) = path else { return Ok(None) };
            let target = Target::create(p, paths.in_place)?;
            let mut w = BufWriter::new(target.file.try_clone()?);
            w.write_all(start.as_bytes())?;
            Ok(Some((w, target)))
        };
        let mut dirs = Vec::new();
        if let Some(base) = &paths.attachments {
            for (i, name) in unique_names(folders, "General").into_iter().enumerate() {
                dirs.push((i, base.join(name)));
            }
        }
        Ok(Sink {
            state: Mutex::new(State {
                turn: 0,
                lengths: vec![0; mboxes.len()],
                csv: table(&paths.csv, CSV_HEADER)?,
                json: table(&paths.json, "[")?,
                json_empty: true,
                names: HashSet::new(),
                error: None,
            }),
            turn_changed: Condvar::new(),
            failed: AtomicBool::new(false),
            mboxes,
            mbox_of,
            dirs,
            overwrite,
        })
    }

    pub fn has_failed(&self) -> bool {
        self.failed.load(Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write the batch once all earlier ones are placed. Unless `last`, the turn stays with this batch
    /// number, so an oversized batch can be written in pieces. Leaves the batch empty.
    pub fn write(&self, number: usize, batch: &mut Batch, last: bool) {
        let mut st = self.lock();
        while st.turn != number && !self.has_failed() {
            st = self.turn_changed.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        if self.has_failed() {
            return;
        }
        let placed = self.place(&mut st, batch);
        if last {
            st.turn += 1;
        }
        drop(st);
        self.turn_changed.notify_all();

        if let Err(e) = placed.and_then(|(mbox, files)| self.write_out(batch, mbox, files)) {
            self.fail(e);
        }
        batch.clear();
    }

    pub fn fail(&self, e: anyhow::Error) {
        let mut st = self.lock();
        st.error.get_or_insert(e);
        self.failed.store(true, Relaxed);
        drop(st);
        self.turn_changed.notify_all();
    }

    #[allow(clippy::type_complexity)]
    fn place(&self, st: &mut State, batch: &Batch) -> Result<(Option<(usize, u64)>, Vec<PathBuf>)> {
        let mbox = self.mbox_of.get(batch.folder).map(|&i| {
            let offset = st.lengths[i];
            st.lengths[i] += batch.mbox.len() as u64;
            (i, offset)
        });
        if let Some((w, t)) = &mut st.csv {
            w.write_all(batch.csv.as_bytes()).with_context(|| format!("cannot write '{}'", t.path.display()))?;
        }
        if let Some((w, t)) = &mut st.json {
            if !batch.json.is_empty() {
                // Records come with a leading comma, which the very first one must not have
                let s = if st.json_empty { &batch.json[1..] } else { &batch.json };
                st.json_empty = false;
                w.write_all(s.as_bytes()).with_context(|| format!("cannot write '{}'", t.path.display()))?;
            }
        }
        let mut files = Vec::new();
        if let Some((id, dir)) = self.dirs.get(batch.folder) {
            for a in &batch.extracted {
                let (stem, ext) = match a.name.rfind('.') {
                    Some(i) if i > 0 => a.name.split_at(i),
                    _ => (&a.name[..], ""),
                };
                let mut name = a.name.clone();
                for n in 1.. {
                    let path = dir.join(&name);
                    if (self.overwrite || !path.exists()) && st.names.insert((*id, name.to_lowercase())) {
                        files.push(path);
                        break;
                    }
                    name = format!("{stem}_{n}{ext}");
                }
            }
        }
        Ok((mbox, files))
    }

    fn write_out(&self, batch: &Batch, mbox: Option<(usize, u64)>, files: Vec<PathBuf>) -> Result<()> {
        if let Some((i, offset)) = mbox {
            let t = &self.mboxes[i];
            write_at(&t.file, &batch.mbox, offset).with_context(|| format!("cannot write '{}'", t.tmp.display()))?;
        }
        for (path, a) in files.iter().zip(&batch.extracted) {
            let dir = path.parent().ok_or_else(|| anyhow!("invalid attachment path"))?;
            fs::create_dir_all(dir)
                .and_then(|_| fs::write(path, &a.data))
                .with_context(|| format!("cannot write '{}'", path.display()))?;
        }
        Ok(())
    }

    /// Flush everything to disk and give the files their final names. Returns the mbox bytes written.
    pub fn finish(self) -> Result<u64> {
        let st = self.state.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = st.error {
            return Err(e);
        }
        for t in self.mboxes {
            t.finish()?;
        }
        let end = if st.json_empty { "]\n" } else { "\n]\n" };
        for (table, end) in [(st.csv, ""), (st.json, end)] {
            if let Some((mut w, target)) = table {
                w.write_all(end.as_bytes())?;
                w.flush().with_context(|| format!("cannot write '{}'", target.path.display()))?;
                drop(w);
                target.finish()?;
            }
        }
        Ok(st.lengths.iter().sum())
    }
}

/// A distinct, valid file name for every folder path, also on case-insensitive file systems.
pub fn unique_names(folders: &[String], fallback: &str) -> Vec<String> {
    let mut used = HashSet::new();
    let make = |f: &String| {
        let s = sanitize(f);
        let base = if s.trim_matches('_').is_empty() { fallback.to_owned() } else { s };
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.to_lowercase()) {
            name = format!("{base}_{n}");
            n += 1;
        }
        name
    };
    folders.iter().map(make).collect()
}

/// Refuse to write over the file being read.
pub fn check_not_input(input: &Path, output: &Path) -> Result<()> {
    if let (Ok(a), Ok(b)) = (input.canonicalize(), output.canonicalize()) {
        if a == b {
            bail!("'{}' is the input file; choose another output", output.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_file_names_are_distinct() {
        let f = ["Inbox", "inbox", "A/B", "A:B", ""].map(String::from);
        assert_eq!(unique_names(&f, "General"), ["Inbox", "inbox_2", "A_B", "A_B_2", "General"]);
    }
}
