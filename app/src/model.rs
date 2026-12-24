//! State of the app, and everything that happens outside of the window.

use chrono::{DateTime, TimeDelta, Utc};
use gpui_kit::component::date_picker::{DatePickerEvent, DatePickerState};
use gpui_kit::*;
use jiff::{civil::Date, tz::TimeZone, ToSpan, ZonedDateTime};
use pst2mbox::convert::{scan, Monitor, Options, Summary};
use pst2mbox::task::{self, Outcome, Target, RESERVE};
use pst2mbox::thunderbird::{self, free_space, is_running, Account, Kind, Profile};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    Choose,
    Setup,
    Convert,
    Done,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Period {
    All,
    LastYear,
    Custom,
}

pub struct PstFile {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    /// `None` while counting
    pub messages: Option<usize>,
}

/// A row in the list of accounts
#[derive(Clone)]
pub struct Choice {
    pub account: Account,
    pub profile: PathBuf,
    /// Set if there are several profiles
    pub profile_name: Option<String>,
    /// Where the mail really goes. For IMAP accounts, that is Local Folders of the same profile.
    pub server: Option<String>,
}

pub struct Job {
    pub monitor: Arc<Monitor>,
    pub started: Instant,
    /// Since when everything is converted
    pub finishing: Option<Instant>,
    pub cancelling: bool,
    /// The progress on screen, which follows the real one smoothly
    pub shown: f32,
}

pub struct Report {
    pub summary: Summary,
    pub place: String,
}

/// Why the conversion cannot start, or what to know before
#[derive(PartialEq, Debug)]
pub enum Notice {
    Blocked(String),
    Hint(String),
}

pub struct Model {
    pub step: Step,
    pub step_since: Instant,
    pub previous: Step,
    pub started: Instant,
    pub file: Option<PstFile>,
    pub choices: Vec<Choice>,
    pub to_files: bool,
    pub choice: usize,
    pub one_file: bool,
    pub attachments: bool,
    /// Where the directory with the files is created
    pub parent: PathBuf,
    pub period: Period,
    pub from: Entity<DatePickerState>,
    pub to: Entity<DatePickerState>,
    pub thunderbird_open: bool,
    free: Option<u64>,
    pub error: Option<String>,
    pub job: Option<Job>,
    pub report: Option<Report>,
    closing: bool,
    _subscriptions: Vec<Subscription>,
}

/// Runs on another thread and turns a crash into an error.
fn guarded<T>(f: impl FnOnce() -> anyhow::Result<T>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(|e| format!("{e:#}")),
        Err(_) => Err("internal error, please report it".into()),
    }
}

fn utc(date: Date) -> Option<DateTime<Utc>> {
    let t = date.to_zoned_datetime(TimeZone::system()).ok()?.timestamp();
    DateTime::from_timestamp(t.as_second(), 0)
}

pub fn choices(profiles: Vec<Profile>) -> Vec<Choice> {
    let several = profiles.len() > 1;
    let mut out = Vec::new();
    for p in profiles {
        let local = p.accounts.iter().find(|a| a.kind == Kind::Local && a.unsupported.is_none());
        let local = local.map(|a| a.server.clone());
        for account in p.accounts {
            let server = match account.kind {
                Kind::Imap => local.clone(),
                _ => account.unsupported.is_none().then(|| account.server.clone()),
            };
            let profile_name = several.then(|| p.name.clone());
            out.push(Choice { account, profile: p.dir.clone(), profile_name, server });
        }
    }
    out
}

impl Model {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let today = ZonedDateTime::now().date();
        let mut picker = |date: Date| {
            let state = cx.new(|cx| {
                let mut s = DatePickerState::new(window, cx).date_format("%-d %b %Y");
                s.set_date(date, window, cx);
                s
            });
            (cx.subscribe(&state, |_: &mut Self, _, _: &DatePickerEvent, cx| cx.notify()), state)
        };
        let (s1, from) = picker(Date::new(today.year() - 1, 1, 1).unwrap_or(today));
        let (s2, to) = picker(today);
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| this.update(cx, |m, _| m.may_close()).unwrap_or(true));

        let now = Instant::now();
        let mut model = Model {
            step: Step::Choose,
            step_since: now,
            previous: Step::Choose,
            started: now,
            file: None,
            choices: Vec::new(),
            to_files: false,
            choice: 0,
            one_file: false,
            attachments: false,
            parent: PathBuf::new(),
            period: Period::All,
            from,
            to,
            thunderbird_open: false,
            free: None,
            error: None,
            job: None,
            report: None,
            closing: false,
            _subscriptions: vec![s1, s2],
        };
        // A file dropped onto the program's icon
        if let Some(path) = std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_file()) {
            model.open(path, cx);
        }
        Self::watch(cx);
        model
    }

    /// Keep an eye on Thunderbird and on the free space while the user decides.
    fn watch(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(800)).await;
            let Ok(place) = this.update(cx, |m, _| (m.step == Step::Setup).then(|| m.place())) else { return };
            let Some((profile, dir)) = place else { continue };
            let look = move || (profile.is_some_and(|p| is_running(&p)), free_space(&dir));
            let (open, free) = cx.background_executor().spawn(async move { look() }).await;
            let changed = this.update(cx, |m, cx| {
                if (m.thunderbird_open, m.free) != (open, free) {
                    (m.thunderbird_open, m.free) = (open, free);
                    cx.notify();
                }
            });
            if changed.is_err() {
                return;
            }
        })
        .detach();
    }

    /// The Thunderbird profile and the directory that will be written to
    fn place(&self) -> (Option<PathBuf>, PathBuf) {
        match self.chosen() {
            Some(c) => (Some(c.profile.clone()), c.profile.clone()),
            None => (None, self.parent.clone()),
        }
    }

    fn look_now(&mut self) {
        let (profile, dir) = self.place();
        self.thunderbird_open = profile.is_some_and(|p| is_running(&p));
        self.free = free_space(&dir);
    }

    pub fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.previous = self.step;
        self.step = step;
        self.step_since = Instant::now();
        cx.notify();
    }

    /// The selected account, unless files are wanted
    pub fn chosen(&self) -> Option<&Choice> {
        if self.to_files {
            return None;
        }
        self.choices.get(self.choice)
    }

    // ---------------------------------------------------------------- choosing a file

    pub fn browse(&mut self, cx: &mut Context<Self>) {
        let options =
            PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Choose".into()) };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            let paths = match answer.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Err(e)) => {
                    return this.update(cx, |m, cx| {
                        m.error = Some(format!("Cannot show the file dialog: {e}. Drop the file here instead"));
                        cx.notify();
                    })
                }
                _ => return Ok(()),
            };
            this.update(cx, |m, cx| paths.into_iter().next().into_iter().for_each(|p| m.open(p, cx)))
        })
        .detach();
    }

    pub fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.step != Step::Choose {
            return;
        }
        self.error = None;
        let path = std::path::absolute(&path).unwrap_or(path);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.parent = path.parent().unwrap_or(Path::new("")).to_owned();
        self.file = Some(PstFile { path: path.clone(), name, bytes: 0, messages: None });
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            guarded(|| {
                let scan = scan(&path)?;
                Ok((scan, choices(thunderbird::profiles())))
            })
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |m, cx| {
                let Some(file) = &mut m.file else { return };
                match result {
                    Ok((scan, choices)) => {
                        file.bytes = scan.bytes;
                        file.messages = Some(scan.messages);
                        let usable = choices.iter().position(|c| c.server.is_some());
                        m.choices = choices;
                        m.choice = usable.unwrap_or(0);
                        m.to_files = usable.is_none();
                        m.look_now();
                        m.go(Step::Setup, cx);
                    }
                    Err(e) => {
                        m.file = None;
                        m.error = Some(e);
                        cx.notify();
                    }
                }
            })
        })
        .detach();
    }

    // ---------------------------------------------------------------- settings

    pub fn set(&mut self, change: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        change(self);
        self.error = None;
        self.look_now();
        cx.notify();
    }

    pub fn browse_parent(&mut self, cx: &mut Context<Self>) {
        let options =
            PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Choose".into()) };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else { return Ok(()) };
            let Some(path) = paths.into_iter().next() else { return Ok(()) };
            this.update(cx, |m, cx| m.set(|m| m.parent = path, cx))
        })
        .detach();
    }

    /// First and last day
    fn days(&self, cx: &App) -> (Option<Date>, Option<Date>) {
        let day = |s: &Entity<DatePickerState>| s.read(cx).date_time().start().map(|d| d.date());
        match self.period {
            Period::All => (None, None),
            Period::LastYear => (ZonedDateTime::now().date().checked_sub(1.year()).ok(), None),
            Period::Custom => (day(&self.from), day(&self.to)),
        }
    }

    fn valid_days(&self, cx: &App) -> bool {
        let (from, to) = self.days(cx);
        match self.period {
            Period::Custom => from.is_some() && to.is_some() && from <= to,
            _ => true,
        }
    }

    pub fn period_text(&self, cx: &App) -> String {
        let f = |d: Option<Date>| d.map(|d| d.strftime("%-d %b %Y").to_string()).unwrap_or_default();
        let (from, to) = self.days(cx);
        match (self.period, self.file.as_ref()) {
            (Period::All, Some(file)) => format!("All {} emails", number(file.messages.unwrap_or(0))),
            (Period::Custom, _) => format!("Emails from {} to {}", f(from), f(to)),
            _ => format!("Emails since {}", f(from)),
        }
    }

    pub fn notice(&self, cx: &App) -> Option<Notice> {
        let file = self.file.as_ref()?;
        let blocked = |s: &str| Some(Notice::Blocked(s.into()));
        if file.messages == Some(0) {
            return blocked("This file contains no emails");
        }
        if !self.valid_days(cx) {
            return blocked("Pick a start date before the end date");
        }
        if !self.to_files && self.chosen().is_none_or(|c| c.server.is_none()) {
            return blocked("Choose an account");
        }
        if self.thunderbird_open {
            return blocked("Thunderbird is open. Close it to continue");
        }
        if let Some(e) = &self.error {
            return Some(Notice::Hint(sentence(e)));
        }
        let free = self.free?;
        if free < RESERVE {
            return blocked("The drive is almost full");
        }
        // How much a period needs is known only afterwards
        if self.period == Period::All && free < file.bytes + RESERVE {
            return Some(Notice::Blocked(format!(
                "Needs about {}, only {} free",
                size_text(file.bytes + RESERVE),
                size_text(free)
            )));
        }
        // Attachments grow by a third in emails, and are stored twice if they are saved as files as well
        let likely = file.bytes / 5 * if self.to_files && self.attachments { 12 } else { 7 };
        if self.period == Period::All && free < likely + RESERVE {
            return Some(Notice::Hint(format!("Only {} free. Stops safely if it does not fit", size_text(free))));
        }
        None
    }

    // ---------------------------------------------------------------- conversion

    pub fn start(&mut self, cx: &mut Context<Self>) {
        // Everything may have changed since the last look
        self.error = None;
        self.look_now();
        let Some(file) = &self.file else { return };
        if self.step != Step::Setup || matches!(self.notice(cx), Some(Notice::Blocked(_))) {
            return cx.notify();
        }
        let (from, to) = self.days(cx);
        let end = to.and_then(|d| d.tomorrow().ok()).and_then(utc).map(|t| t - TimeDelta::microseconds(1));
        let options = Options { input: file.path.clone(), from: from.and_then(utc), to: end, ..Default::default() };
        let target = match self.chosen() {
            Some(c) => {
                let Some(server) = c.server.clone() else { return };
                Target::Thunderbird { profile: c.profile.clone(), server }
            }
            None => {
                Target::Files { parent: self.parent.clone(), one_file: self.one_file, attachments: self.attachments }
            }
        };
        let monitor = Arc::new(Monitor::default());
        let job =
            Job { monitor: monitor.clone(), started: Instant::now(), finishing: None, cancelling: false, shown: 0. };
        self.job = Some(job);
        self.report = None;
        self.go(Step::Convert, cx);

        let work = cx.background_executor().spawn(async move { guarded(|| task::run(options, &target, &monitor)) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            // Let the last step be seen even if it took no time
            let wait = this.update(cx, |m, _| {
                let since = m.job.as_mut().map(|j| j.finishing.get_or_insert_with(Instant::now).elapsed());
                let shown = Duration::from_millis(if m.to_files { 300 } else { 1800 });
                if result.is_ok() && !m.closing {
                    shown.saturating_sub(since.unwrap_or_default())
                } else {
                    Duration::ZERO
                }
            })?;
            cx.background_executor().timer(wait).await;
            this.update(cx, |m, cx| m.finished(result, cx))
        })
        .detach();
    }

    fn finished(&mut self, result: Result<Outcome, String>, cx: &mut Context<Self>) {
        let cancelled = self.job.take().is_some_and(|j| j.cancelling);
        if self.closing {
            return cx.quit();
        }
        match result {
            Ok(Outcome { summary, place }) => {
                self.report = Some(Report { summary, place });
                self.go(Step::Done, cx);
            }
            Err(e) => {
                self.error = (!cancelled).then_some(e);
                self.look_now();
                self.go(Step::Setup, cx);
            }
        }
    }

    pub fn cancel(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancelling = true;
            job.monitor.cancel();
        }
    }

    /// Closing during a conversion first cancels it and removes what was written. The app quits after that.
    pub fn may_close(&mut self) -> bool {
        self.closing = true;
        self.cancel();
        self.job.is_none()
    }

    // ---------------------------------------------------------------- afterwards

    pub fn show_result(&mut self, cx: &mut Context<Self>) {
        let Some(report) = &self.report else { return };
        if self.to_files {
            return cx.reveal_path(Path::new(&report.place));
        }
        if let Err(e) = open_thunderbird(self.chosen().and_then(|c| c.profile_name.as_deref())) {
            self.error = Some(format!("Cannot open Thunderbird: {e}"));
            cx.notify();
        }
    }

    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        self.error = None;
        self.go(Step::Choose, cx);
    }
}

/// `profile` is only given if there are several.
fn open_thunderbird(profile: Option<&str>) -> std::io::Result<()> {
    let arguments: Vec<&str> = profile.map(|p| vec!["-P", p]).unwrap_or_default();
    let spawn = |program: &str, first: &[&str]| Command::new(program).args(first).args(&arguments).spawn().map(drop);
    if cfg!(target_os = "macos") {
        let first: &[&str] =
            if arguments.is_empty() { &["-a", "Thunderbird"] } else { &["-a", "Thunderbird", "--args"] };
        return spawn("open", first);
    }
    if cfg!(windows) {
        let dirs = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter().filter_map(std::env::var_os);
        for dir in dirs {
            let program = PathBuf::from(dir).join("Mozilla Thunderbird").join("thunderbird.exe");
            if program.is_file() {
                return spawn(&program.to_string_lossy(), &[]);
            }
        }
        // The Microsoft Store version
        return spawn("thunderbird.exe", &[]);
    }
    spawn("thunderbird", &[])
        .or_else(|_| spawn("flatpak", &["run", "org.mozilla.Thunderbird"]))
        .or_else(|_| spawn("snap", &["run", "thunderbird"]))
}

// ---------------------------------------------------------------- texts

pub fn sentence(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

pub fn number(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Like Windows Explorer, a GB has 1024³ bytes
pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.;
    match mb {
        mb if mb >= 1024. => format!("{:.1} GB", mb / 1024.),
        mb if mb >= 10. => format!("{mb:.0} MB"),
        mb => format!("{:.1} MB", mb.max(0.1)),
    }
}

pub fn time_text(seconds: f64) -> String {
    let s = seconds.round().max(1.) as u64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::{number, size_text, time_text};

    #[test]
    fn texts() {
        assert_eq!([0, 999, 1000, 94821, 1234567].map(number), ["0", "999", "1,000", "94,821", "1,234,567"]);
        assert_eq!([0, 13984768, 51002736640].map(size_text), ["0.1 MB", "13 MB", "47.5 GB"]);
        assert_eq!([0.2, 59.4, 180., 7300.].map(time_text), ["1 s", "59 s", "3 min 0 s", "2 h 1 min"]);
    }
}
