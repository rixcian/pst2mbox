//! Conversion options and the parallel conversion itself.

use crate::message::{Content, Counters, Message};
use crate::mime;
use crate::ndb::{Node, Pst};
use crate::output::{self, Batch, Extracted, Paths, Sink};
pub use crate::store::Folder;
use crate::store::{self, ORPHAN_FOLDER};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Write as _};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

#[derive(Default, Debug)]
pub struct Options {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub verbose: bool,
    pub quiet: bool,
    pub overwrite: bool,
    pub split_folders: bool,
    pub include_orphans: bool,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub folder: Option<String>,
    pub sender: Option<String>,
    pub recipient: Option<String>,
    pub search: Option<String>,
    pub attachments_dir: Option<PathBuf>,
    pub csv: Option<PathBuf>,
    pub json: Option<PathBuf>,
    pub dry_run: bool,
    pub stats_only: bool,
    /// 0 = one per CPU core
    pub threads: usize,
    /// Mark read, replied and flagged emails for Thunderbird
    pub mozilla_status: bool,
}

/// Parse a date filter. A bare date used as the upper bound includes that whole day.
pub fn parse_date(s: &str, upper: bool) -> Result<DateTime<Utc>, String> {
    let s = s.trim();
    for f in ["%Y-%m-%d", "%Y/%m/%d"] {
        if let Ok(d) = NaiveDate::parse_from_str(s, f) {
            let start = d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc();
            let end = || start.checked_add_days(Days::new(1))?.checked_sub_signed(chrono::TimeDelta::microseconds(1));
            return Ok(if upper { end().unwrap_or(start) } else { start });
        }
    }
    for f in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(s, f) {
            return Ok(d.and_utc());
        }
    }
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.to_utc())
        .map_err(|_| format!("invalid date '{s}', expected YYYY-MM-DD or YYYY-MM-DD HH:MM:SS"))
}

impl Options {
    fn needle(s: &Option<String>) -> Option<String> {
        s.as_ref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
    }
}

/// Lowercased filters
struct Filter {
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    sender: Option<String>,
    recipient: Option<String>,
    search: Option<String>,
}

impl Filter {
    fn accepts(&self, m: &Message) -> bool {
        let has = |hay: String, needle: &String| hay.to_lowercase().contains(needle);
        let recipients = || [&m.to, &m.cc, &m.bcc].map(|r| r.display()).join(" ");
        // Search the HTML source only if there is no plain text version
        let body = if m.text.is_empty() { &m.html } else { &m.text };
        self.from.is_none_or(|d| m.date >= d)
            && self.to.is_none_or(|d| m.date <= d)
            && self.sender.as_ref().is_none_or(|n| has(format!("{} {}", m.from.name, m.from.email), n))
            && self.recipient.as_ref().is_none_or(|n| has(recipients(), n))
            && self.search.as_ref().is_none_or(|n| has(format!("{} {body}", m.subject), n))
    }
}

fn csv_field(out: &mut String, s: &str) {
    if s.contains([',', '"', '\n', '\r']) {
        let _ = write!(out, "\"{}\"", s.replace('"', "\"\""));
    } else {
        out.push_str(s);
    }
}

fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn metadata(batch: &mut Batch, m: &Message, folder: &str, csv: bool, json: bool) {
    let names: Vec<&str> = m.attachments.iter().map(|a| a.name.as_str()).collect();
    let fields = [
        ("folder", folder.to_owned()),
        ("subject", m.subject.clone()),
        ("from", m.from.display()),
        ("to", m.to.display()),
        ("cc", m.cc.display()),
        ("bcc", m.bcc.display()),
        ("date", m.date.to_rfc3339_opts(SecondsFormat::AutoSi, false)),
        ("message_id", m.message_id.clone()),
    ];
    if csv {
        for (_, v) in &fields {
            csv_field(&mut batch.csv, v);
            batch.csv.push(',');
        }
        let _ = write!(batch.csv, "{},", names.len());
        csv_field(&mut batch.csv, &names.join("; "));
        batch.csv.push_str("\r\n");
    }
    if json {
        let j = &mut batch.json;
        j.push_str(",\n  {\n");
        for (k, v) in &fields {
            let _ = write!(j, "    \"{k}\": ");
            json_string(j, v);
            j.push_str(",\n");
        }
        let _ = write!(j, "    \"attachments_count\": {},\n    \"attachments\": [", names.len());
        for (i, n) in names.iter().enumerate() {
            j.push_str(if i == 0 { "\n      " } else { ",\n      " });
            json_string(j, n);
        }
        j.push_str(if names.is_empty() { "]\n  }" } else { "\n    ]\n  }" });
    }
}

/// State of a running conversion, to show progress and to cancel it
#[derive(Default)]
pub struct Monitor {
    total: AtomicUsize,
    converted: AtomicUsize,
    filtered: AtomicUsize,
    failed: AtomicUsize,
    cancelled: AtomicBool,
}

impl Monitor {
    /// (processed, total) messages; the total is 0 until the file has been examined
    pub fn progress(&self) -> (usize, usize) {
        let done = self.converted.load(Relaxed) + self.filtered.load(Relaxed) + self.failed.load(Relaxed);
        let total = self.total.load(Relaxed);
        (done.min(total), total)
    }
    pub fn converted(&self) -> usize {
        self.converted.load(Relaxed)
    }
    /// The conversion then ends with an error soon
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
}

/// Print the progress until the conversion is finished.
fn report(monitor: &Monitor, finished: &AtomicBool, start: Instant) {
    let tty = io::stderr().is_terminal();
    let interval = Duration::from_millis(if tty { 500 } else { 10_000 });
    let mut shown = false;
    loop {
        std::thread::park_timeout(interval);
        if finished.load(Acquire) {
            break;
        }
        let ((done, total), secs) = (monitor.progress(), start.elapsed().as_secs_f64());
        if done == 0 {
            continue;
        }
        let eta = secs / done as f64 * (total - done) as f64;
        let line = format!(
            "{done}/{total} messages ({:.0}%), {:.0}/s, about {} left",
            done as f64 * 100.0 / total as f64,
            done as f64 / secs,
            duration(eta)
        );
        if tty {
            eprint!("\r{line:<78}");
            shown = true;
        } else {
            eprintln!("{line}");
        }
    }
    if shown {
        eprint!("\r{:<78}\r", "");
    }
}

/// Like `println!`, but does not panic if the reader is gone, as in `pst2mbox ... | head`.
macro_rules! say {
    ($($arg:tt)*) => {{ let _ = writeln!(io::stdout(), $($arg)*); }};
}

fn duration(secs: f64) -> String {
    match secs {
        s if s < 60.0 => format!("{s:.0} s"),
        s if s < 3600.0 => format!("{:.0} min", s / 60.0),
        s => format!("{:.1} h", s / 3600.0),
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

/// Ask before replacing files. Without a terminal, `--overwrite` is required instead.
fn confirm_overwrite(existing: &[PathBuf]) -> Result<()> {
    let Some(first) = existing.first() else { return Ok(()) };
    let what = match existing.len() {
        1 => format!("'{}' already exists", first.display()),
        n => format!("'{}' and {} other output file(s) already exist", first.display(), n - 1),
    };
    if !io::stdin().is_terminal() {
        bail!("{what}; use --overwrite to replace");
    }
    print!("{what}. Overwrite? (y/N): ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        bail!("cancelled");
    }
    Ok(())
}

fn output_paths(o: &Options, folders: &[Folder]) -> Result<Paths> {
    if o.dry_run {
        return Ok(Paths::default());
    }
    let mut paths = Paths {
        csv: o.csv.clone(),
        json: o.json.clone(),
        attachments: o.attachments_dir.clone(),
        ..Default::default()
    };
    if let Some(out) = &o.output {
        if o.split_folders {
            fs::create_dir_all(out).with_context(|| format!("cannot create directory '{}'", out.display()))?;
            let names: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
            paths.mboxes =
                output::unique_names(&names, "Inbox").into_iter().map(|n| out.join(format!("{n}.mbox"))).collect();
        } else {
            if out.is_dir() {
                bail!("'{}' is a directory; give a file name or use --split-folders", out.display());
            }
            // At least one entry, so that a PST without messages yields an empty mbox
            paths.mboxes = vec![out.clone(); folders.len().max(1)];
        }
    }
    let mut existing: Vec<PathBuf> = Vec::new();
    let mut distinct: Vec<&Path> = Vec::new();
    let single = if o.split_folders { &paths.mboxes[..] } else { &paths.mboxes[..paths.mboxes.len().min(1)] };
    for p in single.iter().chain(&paths.csv).chain(&paths.json) {
        output::check_not_input(&o.input, p)?;
        if !o.split_folders && distinct.contains(&p.as_path()) {
            bail!("'{}' is given for two different outputs", p.display());
        }
        distinct.push(p);
        if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("cannot create directory '{}'", dir.display()))?;
        }
        if p.exists() {
            existing.push(p.clone());
        }
    }
    if !o.overwrite {
        confirm_overwrite(&existing)?;
    }
    Ok(paths)
}

/// Large batches are written in pieces of about this size to limit memory use.
const FLUSH_SIZE: usize = 32 << 20;
const BATCH_MESSAGES: usize = 16;

struct Job<'a> {
    pst: &'a Pst<'a>,
    folders: &'a [Folder],
    batches: Vec<(usize, &'a [Node])>,
    filter: Filter,
    sink: Sink,
    csv: bool,
    json: bool,
    extract: bool,
    dry_run: bool,
    mozilla_status: bool,
    next: AtomicUsize,
    monitor: &'a Monitor,
    log: Logger<'a>,
    verbose: bool,
    counters: Counters,
}

impl Job<'_> {
    fn worker(&self) {
        let mut batch = Batch::default();
        loop {
            let number = self.next.fetch_add(1, Relaxed);
            let Some(&(folder, nodes)) = self.batches.get(number) else { return };
            if self.monitor.is_cancelled() {
                self.sink.fail(anyhow::anyhow!("cancelled"));
            }
            if self.sink.has_failed() {
                return;
            }
            batch.folder = folder;
            for node in nodes {
                let (mbox, csv, json, files) =
                    (batch.mbox.len(), batch.csv.len(), batch.json.len(), batch.extracted.len());
                // A bug triggered by one damaged message must not cost all the others
                let result = catch_unwind(AssertUnwindSafe(|| self.message(node, &mut batch)));
                match result {
                    Ok(Some(true)) => self.monitor.converted.fetch_add(1, Relaxed),
                    Ok(Some(false)) => self.monitor.filtered.fetch_add(1, Relaxed),
                    _ => {
                        batch.mbox.truncate(mbox);
                        batch.csv.truncate(csv);
                        batch.json.truncate(json);
                        batch.extracted.truncate(files);
                        batch.extracted_bytes = batch.extracted.iter().map(|e| e.data.len()).sum();
                        (self.log)(Log::Problem(format!(
                            "Cannot read message {:#x} in folder '{}'",
                            node.nid, self.folders[folder].path
                        )));
                        self.monitor.failed.fetch_add(1, Relaxed)
                    }
                };
                if batch.size() > FLUSH_SIZE {
                    self.sink.write(number, &mut batch, false);
                }
            }
            self.sink.write(number, &mut batch, true);
        }
    }

    /// `Some(false)` if the message was filtered out, `None` if it is unreadable
    fn message(&self, node: &Node, batch: &mut Batch) -> Option<bool> {
        let folder = &self.folders[batch.folder].path;
        let (mut m, props) = Message::read(self.pst, node, &self.counters)?;
        if !self.filter.accepts(&m) {
            return Some(false);
        }
        m.read_attachments(&props, &self.counters);
        drop(props);
        if self.verbose {
            (self.log)(Log::Problem(format!("{folder}: {} ({} attachments)", m.subject, m.attachments.len())));
        }
        if self.dry_run {
            return Some(true);
        }
        mime::write_mbox(&mut batch.mbox, &m, folder, self.mozilla_status);
        metadata(batch, &m, folder, self.csv, self.json);
        if self.extract {
            for a in m.attachments {
                let data = match a.content {
                    Content::File { data, .. } => data,
                    Content::Message(inner) => {
                        let mut out = Vec::new();
                        mime::write_message(&mut out, &inner, None, "");
                        out
                    }
                };
                batch.extracted_bytes += data.len();
                batch.extracted.push(Extracted { name: a.name, data });
            }
        }
        Some(true)
    }
}

pub enum Log {
    Info(String),
    Problem(String),
}

pub type Logger<'a> = &'a (dyn Fn(Log) + Sync);

/// Chooses the mbox file of every folder. The files are written in place, so the caller has to remove them if the
/// conversion fails.
pub type Placement<'a> = &'a dyn Fn(&[Folder]) -> Result<Vec<PathBuf>>;

pub struct Summary {
    pub converted: usize,
    pub filtered: usize,
    pub attachments: u64,
    pub attachment_bytes: u64,
    /// Size of the PST
    pub input_bytes: u64,
    /// Size of all mbox files
    pub written: u64,
    pub seconds: f64,
    pub warnings: Vec<String>,
    /// Whether everything could be read
    pub complete: bool,
}

fn with_pst<R>(path: &Path, f: impl FnOnce(&Pst, u64) -> Result<R>) -> Result<R> {
    let file = File::open(path)
        .with_context(|| format!("cannot open '{}' (if Outlook is running, close it first)", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("'{}' is not a file", path.display());
    }
    // SAFETY: the mapping is read-only and all accesses are bounds checked. Like any memory-mapped reader,
    // this relies on no other program truncating the file meanwhile.
    let map = unsafe { memmap2::Mmap::map(&file) }.with_context(|| format!("cannot read '{}'", path.display()))?;
    let pst = Pst::open(&map).with_context(|| format!("cannot read '{}'", path.display()))?;
    f(&pst, map.len() as u64)
}

pub struct Scan {
    pub bytes: u64,
    pub messages: usize,
}

/// Count the messages without reading them.
pub fn scan(path: &Path) -> Result<Scan> {
    with_pst(path, |pst, bytes| {
        let messages = store::plan(pst).folders.iter().map(|f| f.messages.len()).sum();
        Ok(Scan { bytes, messages })
    })
}

fn print_stats(o: &Options) -> Result<bool> {
    with_pst(&o.input, |pst, _| {
        let mut plan = store::plan(pst);
        add_orphans(o, &mut plan, &|l| print_log(o, l));
        say!("\nFolders with messages: {}", plan.folders.len());
        say!("Total messages:        {}\n", plan.folders.iter().map(|f| f.messages.len()).sum::<usize>());
        for f in &plan.folders {
            say!("{:>9}  {}", f.messages.len(), f.path);
        }
        say!("");
        folder_warnings(&plan).iter().for_each(|w| eprintln!("{w}"));
        Ok(plan.unreadable.is_empty() && plan.missing == 0)
    })
}

fn add_orphans(o: &Options, plan: &mut store::Plan, log: Logger) {
    let orphans = std::mem::take(&mut plan.orphans);
    if orphans.is_empty() {
        return;
    }
    if o.include_orphans {
        log(Log::Info(format!("Including {} orphaned item(s) as '{ORPHAN_FOLDER}'", orphans.len())));
        let names = vec![ORPHAN_FOLDER.into()];
        plan.folders.push(Folder { path: ORPHAN_FOLDER.into(), names, messages: orphans });
    } else {
        let n = orphans.len();
        log(Log::Info(format!("{n} orphaned item(s) belong to no folder; --include-orphans converts them")));
    }
}

fn print_log(o: &Options, l: Log) {
    match l {
        Log::Info(s) if !o.quiet => say!("{s}"),
        Log::Info(_) => {}
        Log::Problem(s) => eprintln!("{s}"),
    }
}

/// Convert with console output. Returns whether everything could be read.
pub fn run(o: &Options) -> Result<bool> {
    if !o.stats_only && !o.dry_run && o.output.is_none() && o.csv.is_none() && o.json.is_none() {
        bail!("an output file is required (unless --stats-only or --dry-run is used)");
    }
    if o.stats_only {
        return print_stats(o);
    }
    let (monitor, finished) = (Monitor::default(), AtomicBool::new(false));
    let summary = std::thread::scope(|s| {
        let reporter = (!o.quiet && !o.verbose).then(|| s.spawn(|| report(&monitor, &finished, Instant::now())));
        let summary = convert(o, &monitor, &|l| print_log(o, l), None);
        finished.store(true, Release);
        if let Some(r) = reporter {
            r.thread().unpark();
        }
        summary
    })?;

    let info = |s: String| print_log(o, Log::Info(s));
    info(String::new());
    info(format!(
        "Messages converted: {}{}",
        summary.converted,
        if o.dry_run { " (dry run, nothing written)" } else { "" }
    ));
    if summary.filtered > 0 {
        info(format!("Filtered out:       {}", summary.filtered));
    }
    info(format!("Attachments:        {} ({:.1} MB)", summary.attachments, mb(summary.attachment_bytes)));
    if let (Some(out), false) = (&o.output, o.dry_run) {
        info(format!("Output:             {} ({:.1} MB)", out.display(), mb(summary.written)));
    }
    let secs = summary.seconds;
    info(format!("Time:               {secs:.1} s ({:.0} MB/s)", mb(summary.input_bytes) / secs));
    summary.warnings.iter().for_each(|w| eprintln!("{w}"));
    if !summary.complete {
        eprintln!("The output is INCOMPLETE. Repairing the PST with Outlook's scanpst.exe may help.");
    }
    Ok(summary.complete)
}

/// Without `placement`, the files are those given in the options.
pub fn convert(o: &Options, monitor: &Monitor, log: Logger, placement: Option<Placement>) -> Result<Summary> {
    with_pst(&o.input, |pst, bytes| convert_pst(o, pst, bytes, monitor, log, placement))
}

fn convert_pst(
    o: &Options,
    pst: &Pst,
    input_bytes: u64,
    monitor: &Monitor,
    log: Logger,
    placement: Option<Placement>,
) -> Result<Summary> {
    let start = Instant::now();
    let info = |s: String| log(Log::Info(s));
    info(format!("Opened {} ({:.1} MB)", o.input.display(), mb(input_bytes)));
    let mut plan = store::plan(pst);
    add_orphans(o, &mut plan, log);

    // Folders are filtered by name up front, so their messages need not be read at all
    let mut skipped = 0;
    if let Some(needle) = Options::needle(&o.folder) {
        plan.folders.retain(|f| {
            let keep = f.path.to_lowercase().contains(&needle);
            if !keep {
                skipped += f.messages.len();
            }
            keep
        });
    }
    let total: usize = plan.folders.iter().map(|f| f.messages.len()).sum();
    monitor.total.store(total, Relaxed);
    let paths = match placement {
        Some(place) => Paths {
            mboxes: place(&plan.folders)?,
            attachments: o.attachments_dir.clone(),
            in_place: true,
            ..Default::default()
        },
        None => output_paths(o, &plan.folders)?,
    };
    let names: Vec<String> = plan.folders.iter().map(|f| f.path.clone()).collect();
    let threads = match o.threads {
        0 => std::thread::available_parallelism().map_or(4, |n| n.get()),
        n => n,
    };

    let mut batches = Vec::new();
    for (i, f) in plan.folders.iter().enumerate() {
        batches.extend(f.messages.chunks(BATCH_MESSAGES).map(|c| (i, c)));
    }
    let job = Job {
        pst,
        folders: &plan.folders,
        batches,
        filter: Filter {
            from: o.from,
            to: o.to,
            sender: Options::needle(&o.sender),
            recipient: Options::needle(&o.recipient),
            search: Options::needle(&o.search),
        },
        csv: paths.csv.is_some(),
        json: paths.json.is_some(),
        extract: paths.attachments.is_some(),
        sink: Sink::create(&paths, &names, o.overwrite)?,
        dry_run: o.dry_run,
        mozilla_status: o.mozilla_status,
        next: AtomicUsize::new(0),
        monitor,
        log,
        verbose: o.verbose,
        counters: Counters::default(),
    };
    info(format!("Converting {total} messages from {} folders with {threads} threads", plan.folders.len()));

    std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads).map(|_| s.spawn(|| job.worker())).collect();
        for w in workers {
            if w.join().is_err() {
                job.sink.fail(anyhow::anyhow!("internal error in a worker thread"));
            }
        }
    });

    let Job { sink, counters, .. } = job;
    let written = sink.finish().map_err(|e| match placement {
        Some(_) => e,
        None => e.context("conversion aborted; incomplete output was left in '*.partial' files"),
    })?;

    let mut warnings = folder_warnings(&plan);
    let mut warn = |n: u64, what: &str| {
        if n > 0 {
            warnings.push(format!("WARNING: {n} {what}"));
        }
        n == 0
    };
    let failed = monitor.failed.load(Relaxed) + plan.missing;
    warn(pst.checksum_errors.load(Relaxed), "checksum mismatch(es): parts of the PST are damaged, check the output");
    warn(counters.linked_attachments.into_inner(), "attachment(s) are only links to files outside the PST");
    let bodies = warn(counters.failed_bodies.into_inner(), "message(s) have an unreadable body");
    let attachments = warn(counters.failed_attachments.into_inner(), "attachment(s) could not be read");
    let messages = warn(failed as u64, "message(s) could not be read and are MISSING from the output");
    Ok(Summary {
        converted: monitor.converted(),
        filtered: monitor.filtered.load(Relaxed) + skipped,
        attachments: counters.attachments.into_inner(),
        attachment_bytes: counters.attachment_bytes.into_inner(),
        input_bytes,
        written,
        seconds: start.elapsed().as_secs_f64(),
        warnings,
        complete: bodies && attachments && messages && plan.unreadable.is_empty(),
    })
}

fn folder_warnings(plan: &store::Plan) -> Vec<String> {
    let recovered = plan.recovered.iter().map(|f| {
        format!("WARNING: the message table of folder '{f}' is damaged; its messages were found via the index")
    });
    let unreadable = plan.unreadable.iter().map(|f| format!("ERROR: folder '{f}' could not be read"));
    recovered.chain(unreadable).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let d = |s, u| parse_date(s, u).unwrap().to_rfc3339_opts(SecondsFormat::AutoSi, true);
        assert_eq!(d("2024-12-31", false), "2024-12-31T00:00:00Z");
        assert_eq!(d("2024-12-31", true), "2024-12-31T23:59:59.999999Z");
        assert_eq!(d("2024/12/31 ", false), "2024-12-31T00:00:00Z");
        assert_eq!(d("2024-12-31 10:20:30", true), "2024-12-31T10:20:30Z");
        assert_eq!(d("2024-12-31T10:20:30+02:00", true), "2024-12-31T08:20:30Z");
        assert!(parse_date("31.12.2024", false).is_err());
    }

    #[test]
    fn escaping() {
        let mut s = String::new();
        csv_field(&mut s, "a,\"b\"");
        assert_eq!(s, "\"a,\"\"b\"\"\"");
        s.clear();
        json_string(&mut s, "a\"\\\n\u{1}ř");
        assert_eq!(s, "\"a\\\"\\\\\\u000a\\u0001ř\"");
    }
}
