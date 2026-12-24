//! Finds Thunderbird's accounts and adds folders to them.
//!
//! In Thunderbird's mbox store, a mail folder is a file, and its subfolders are files in the directory `<name>.sbd`
//! next to it. Thunderbird discovers folders by listing these directories when it starts.
//!
//! Safety: an import holds Thunderbird's own profile lock, so Thunderbird cannot run meanwhile. Everything is first
//! written to a hidden directory, which Thunderbird ignores, and appears under a new name only when complete.

use crate::convert::Folder;
use crate::message::sanitize;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::*};

const IMPORT_NAME: &str = "Outlook import";
/// Starts with a dot, so Thunderbird ignores it
const STAGING: &str = ".pst2mbox-import.partial";
/// Without a server, i.e. Local Folders do not exist yet
const NEW_LOCAL_FOLDERS: &str = "";

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Thunderbird's "Local Folders"
    Local,
    Pop,
    /// Mail lives on the server, so files cannot be added to it
    Imap,
}

#[derive(Clone, Debug)]
pub struct Account {
    /// Thunderbird's key of the server, e.g. `server1`
    pub server: String,
    pub name: String,
    pub kind: Kind,
    /// Why nothing can be imported into it
    pub unsupported: Option<&'static str>,
    dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    pub dir: PathBuf,
    pub accounts: Vec<Account>,
}

// ---------------------------------------------------------------- detection

/// Directories which may contain `profiles.ini`
fn roots() -> Vec<PathBuf> {
    // For tests and unusual setups
    if let Some(dir) = std::env::var_os("PST2MBOX_THUNDERBIRD_DIR") {
        return vec![dir.into()];
    }
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut roots = Vec::new();
    if cfg!(windows) {
        roots.extend(env("APPDATA").map(|d| d.join("Thunderbird")));
        // The Microsoft Store version sees a private copy of %APPDATA%
        let packages = env("LOCALAPPDATA").and_then(|d| fs::read_dir(d.join("Packages")).ok());
        for package in packages.into_iter().flatten().flatten() {
            if package.file_name().to_string_lossy().contains("Thunderbird") {
                roots.push(package.path().join("LocalCache/Roaming/Thunderbird"));
            }
        }
    } else if let Some(home) = env("HOME") {
        if cfg!(target_os = "macos") {
            roots.push(home.join("Library/Thunderbird"));
        } else {
            roots.push(home.join(".thunderbird"));
            roots.push(home.join("snap/thunderbird/common/.thunderbird"));
            roots.push(home.join(".var/app/org.mozilla.Thunderbird/.thunderbird"));
            roots.push(home.join(".var/app/org.mozilla.thunderbird/.thunderbird"));
        }
    }
    roots
}

/// All profiles that have been used, the default one first
pub fn profiles() -> Vec<Profile> {
    roots().iter().flat_map(|r| profiles_in(r)).collect()
}

pub fn profiles_in(root: &Path) -> Vec<Profile> {
    let Ok(ini) = fs::read(root.join("profiles.ini")) else { return Vec::new() };
    let ini = String::from_utf8_lossy(&ini);
    let mut sections: Vec<(&str, HashMap<&str, &str>)> = Vec::new();
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name, HashMap::new()));
        } else if let (Some((k, v)), Some((_, values))) = (line.split_once('='), sections.last_mut()) {
            values.insert(k, v);
        }
    }
    // Each installation remembers its own default profile
    let installed: HashSet<&str> =
        sections.iter().filter(|s| s.0.starts_with("Install")).filter_map(|s| s.1.get("Default").copied()).collect();
    let mut found = Vec::new();
    for (name, values) in &sections {
        let (true, Some(&path)) = (name.starts_with("Profile"), values.get("Path")) else { continue };
        let dir = if values.get("IsRelative") == Some(&"0") { PathBuf::from(path) } else { join(root, path) };
        let Ok(prefs) = Prefs::read(&dir) else { continue };
        let rank = if installed.contains(path) {
            0
        } else if values.get("Default") == Some(&"1") {
            1
        } else {
            2
        };
        let name = values.get("Name").copied().unwrap_or("default").to_owned();
        found.push((rank, Profile { name, accounts: accounts(&dir, &prefs), dir }));
    }
    found.sort_by_key(|p| p.0);
    found.into_iter().map(|p| p.1).collect()
}

fn join(base: &Path, relative: &str) -> PathBuf {
    relative.split(['/', '\\']).filter(|c| !c.is_empty()).fold(base.to_owned(), |p, c| p.join(c))
}

fn accounts(profile: &Path, prefs: &Prefs) -> Vec<Account> {
    let default_store = prefs.get("mail.serverDefaultStoreContractID").unwrap_or("berkeleystore");
    let mut out = Vec::new();
    for account in prefs.list("mail.accountmanager.accounts") {
        let Some(server) = prefs.get(&format!("mail.account.{account}.server")) else { continue };
        let pref = |name: &str| prefs.get(&format!("mail.server.{server}.{name}"));
        let host = pref("hostname").unwrap_or_default();
        let kind = match pref("type") {
            // Unified folders are a hidden account of this type too
            Some("none") if host != "smart mailboxes" && pref("hidden") != Some("true") => Kind::Local,
            Some("pop3") => Kind::Pop,
            Some("imap") => Kind::Imap,
            _ => continue, // feeds, newsgroups, chat, Exchange
        };
        let email = prefs
            .list(&format!("mail.account.{account}.identities"))
            .iter()
            .find_map(|id| prefs.get(&format!("mail.identity.{id}.useremail")));
        let name = pref("name").or(email).filter(|n| !n.is_empty()).unwrap_or(host).to_owned();
        let dir = match (pref("directory-rel").and_then(|d| d.strip_prefix("[ProfD]")), pref("directory")) {
            (Some(relative), _) => join(profile, relative),
            (None, Some(absolute)) => PathBuf::from(absolute),
            (None, None) => profile.join("Mail").join(host),
        };
        let maildir = pref("storeContractID").unwrap_or(default_store).contains("maildir");
        let deferred = pref("deferred_to_account").is_some_and(|a| !a.is_empty());
        let unsupported = match kind {
            Kind::Imap => None,
            _ if maildir => Some("stores every email as a file"),
            Kind::Pop if deferred => Some("keeps its mail in another account"),
            _ => None,
        };
        out.push(Account { server: server.to_owned(), name, kind, unsupported, dir });
    }
    if !out.iter().any(|a| a.kind == Kind::Local) {
        out.push(Account {
            server: NEW_LOCAL_FOLDERS.into(),
            name: "Local Folders".into(),
            kind: Kind::Local,
            unsupported: None,
            dir: profile.join("Mail").join("Local Folders"),
        });
    }
    // Local Folders first: it suits everyone
    out.sort_by_key(|a| a.kind != Kind::Local);
    out
}

// ---------------------------------------------------------------- prefs.js

struct Prefs {
    text: String,
    values: BTreeMap<String, String>,
}

impl Prefs {
    fn read(profile: &Path) -> Result<Self> {
        let path = profile.join("prefs.js");
        let bytes = fs::read(&path).with_context(|| format!("cannot read '{}'", path.display()))?;
        // Changing a file that is not understood completely could damage it
        let text = String::from_utf8(bytes).with_context(|| format!("'{}' is not valid text", path.display()))?;
        let values = text.lines().filter_map(parse_pref).collect();
        Ok(Prefs { text, values })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    fn list(&self, key: &str) -> Vec<&str> {
        self.get(key).unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).collect()
    }

    /// The largest N of all `<prefix>N.…` keys
    fn highest(&self, prefix: &str) -> u32 {
        let number = |k: &String| k.strip_prefix(prefix)?.split('.').next()?.parse().ok();
        self.values.keys().filter_map(number).max().unwrap_or(0)
    }

    /// The file with an additional account "Local Folders", the same way Thunderbird creates it
    fn with_local_folders(&self) -> String {
        let last: u32 = self.get("mail.account.lastKey").and_then(|n| n.parse().ok()).unwrap_or(0);
        let account = last.max(self.highest("mail.account.account")) + 1;
        let server = self.highest("mail.server.server") + 1;
        let mut accounts = self.list("mail.accountmanager.accounts");
        let new = format!("account{account}");
        accounts.push(&new);
        let string = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let changes = [
            ("mail.account.lastKey".to_owned(), account.to_string()),
            (format!("mail.account.account{account}.server"), string(&format!("server{server}"))),
            ("mail.accountmanager.accounts".into(), string(&accounts.join(","))),
            ("mail.accountmanager.localfoldersserver".into(), string(&format!("server{server}"))),
            (format!("mail.server.server{server}.directory-rel"), string("[ProfD]Mail/Local Folders")),
            (format!("mail.server.server{server}.hostname"), string("Local Folders")),
            (format!("mail.server.server{server}.name"), string("Local Folders")),
            (format!("mail.server.server{server}.storeContractID"), string("@mozilla.org/msgstore/berkeleystore;1")),
            (format!("mail.server.server{server}.type"), string("none")),
            (format!("mail.server.server{server}.userName"), string("nobody")),
        ];
        let newline = if self.text.contains("\r\n") { "\r\n" } else { "\n" };
        let replaced = |l: &&str| parse_pref(l).is_none_or(|(k, _)| changes.iter().all(|c| c.0 != k));
        let mut out: String = self.text.lines().filter(replaced).map(|l| format!("{l}{newline}")).collect();
        for (k, v) in &changes {
            out.push_str(&format!("user_pref(\"{k}\", {v});{newline}"));
        }
        out
    }
}

/// `user_pref("key", value);`
fn parse_pref(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("user_pref(")?.strip_suffix(");")?;
    let (key, rest) = parse_string(rest.trim_start())?;
    let value = rest.trim_start().strip_prefix(',')?.trim();
    let value = if value.starts_with('"') { parse_string(value)?.0 } else { value.to_owned() };
    Some((key, value))
}

/// A quoted string with JavaScript escapes at the start of `s`. Returns the rest too.
fn parse_string(s: &str) -> Option<(String, &str)> {
    let mut units: Vec<u16> = Vec::new();
    let mut chars = s.strip_prefix('"')?.chars();
    let hex = |chars: &mut std::str::Chars, n: usize| {
        let digits = chars.as_str().get(..n)?;
        *chars = chars.as_str().get(n..)?.chars();
        u16::from_str_radix(digits, 16).ok()
    };
    loop {
        let c = match chars.next()? {
            '"' => return Some((String::from_utf16_lossy(&units), chars.as_str())),
            '\\' => match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                'x' => {
                    units.push(hex(&mut chars, 2)?);
                    continue;
                }
                'u' => {
                    units.push(hex(&mut chars, 4)?);
                    continue;
                }
                c => c,
            },
            c => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
}

/// Replace `prefs.js`, keeping a backup.
fn add_local_folders(profile: &Path) -> Result<()> {
    let prefs = Prefs::read(profile)?;
    let new = prefs.with_local_folders();
    let path = profile.join("prefs.js");
    let failed = || format!("cannot change '{}'", path.display());
    for n in 1.. {
        let backup =
            profile.join(format!("prefs.js.pst2mbox-backup{}", if n == 1 { String::new() } else { n.to_string() }));
        match OpenOptions::new().write(true).create_new(true).open(&backup) {
            Ok(mut f) => {
                f.write_all(prefs.text.as_bytes()).and_then(|_| f.sync_all()).with_context(failed)?;
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(failed),
        }
    }
    let tmp = profile.join("prefs.js.pst2mbox-new");
    let write = || {
        let mut f = File::create(&tmp)?;
        f.write_all(new.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, fs::metadata(&path)?.permissions())?;
        fs::rename(&tmp, &path)
    };
    write().inspect_err(|_| drop(fs::remove_file(&tmp))).with_context(failed)
}

// ---------------------------------------------------------------- profile lock

/// On Unix, closing any handle of a locked file releases the lock. So while this program holds one, it must not
/// open the file again.
static LOCKED: AtomicBool = AtomicBool::new(false);

/// Holds a profile the way Thunderbird does, which then refuses to start with it.
struct ProfileLock {
    file: Option<File>,
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        self.file = None;
        LOCKED.store(false, Release);
    }
}

impl ProfileLock {
    /// `None` if Thunderbird is running
    fn acquire(profile: &Path) -> Result<Option<Self>> {
        ensure!(!LOCKED.swap(true, AcqRel), "another import is running");
        let mut lock = ProfileLock { file: None };
        lock.file = sys::lock(profile).with_context(|| format!("cannot lock '{}'", profile.display()))?;
        Ok(lock.file.is_some().then_some(lock))
    }
}

/// Whether Thunderbird is using the profile
pub fn is_running(profile: &Path) -> bool {
    !LOCKED.load(Acquire) && sys::is_locked(profile)
}

#[cfg(unix)]
mod sys {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    /// Where the file system has no locks, a symbolic link `<address>:<process id>` serves as one. With a '+' before
    /// the id, there is a real lock as well.
    fn linked_process_runs(profile: &Path) -> bool {
        ["lock", ".parentlock"].iter().any(|name| {
            let Ok(target) = fs::read_link(profile.join(name)) else { return false };
            let target = target.to_string_lossy().into_owned();
            let pid = target.rsplit_once(':').and_then(|(_, pid)| pid.parse::<i32>().ok()).filter(|&p| p > 0);
            if target.contains(":+") {
                return false;
            }
            pid.is_some_and(|pid| {
                // SAFETY: signal 0 only checks whether the process exists
                let exists = unsafe { libc::kill(pid, 0) } == 0;
                exists || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            })
        })
    }

    fn whole_file() -> libc::flock {
        // SAFETY: a plain C struct, for which zero is valid
        let mut l: libc::flock = unsafe { std::mem::zeroed() };
        l.l_type = libc::F_WRLCK as _;
        l.l_whence = libc::SEEK_SET as _;
        l
    }

    pub fn lock(profile: &Path) -> io::Result<Option<File>> {
        if linked_process_runs(profile) {
            return Ok(None);
        }
        let path = profile.join(".parentlock");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        // SAFETY: the descriptor is open and the struct outlives the call
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &whole_file()) } == 0 {
            return Ok(Some(file));
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EAGAIN | libc::EACCES) => Ok(None),
            _ => Err(e),
        }
    }

    pub fn is_locked(profile: &Path) -> bool {
        if linked_process_runs(profile) {
            return true;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(profile.join(".parentlock")) else {
            return false;
        };
        let mut l = whole_file();
        // SAFETY: as above
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut l) == 0 && l.l_type != libc::F_UNLCK as _ }
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: a valid C string, and a struct for which zero is valid
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        (unsafe { libc::statvfs(path.as_ptr(), &mut s) } == 0).then_some(s.f_bavail as u64 * s.f_frsize as u64)
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;

    const ERROR_SHARING_VIOLATION: i32 = 32;

    pub fn lock(profile: &Path) -> io::Result<Option<File>> {
        let path = profile.join("parent.lock");
        match OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(path) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn is_locked(profile: &Path) -> bool {
        // Shares everything, but Thunderbird does not
        let e = File::open(profile.join("parent.lock")).err();
        e.is_some_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0;
        // SAFETY: a terminated string and a valid place for the result; the others are optional
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
}

/// Bytes available to this user on the drive of `dir`, which need not exist yet
pub fn free_space(dir: &Path) -> Option<u64> {
    sys::free_space(dir.ancestors().find(|d| d.exists())?)
}

// ---------------------------------------------------------------- folder names

/// A name that Thunderbird keeps as it is. It looks for a different file if the name is longer than 55 UTF-16
/// units or contains certain characters, and ignores files with certain names.
fn folder_name(name: &str) -> String {
    let mut s: String = sanitize(name).chars().map(|c| if ";#".contains(c) { '_' } else { c }).collect();
    // Newer versions decode %41 to A
    let bytes = s.clone().into_bytes();
    for i in (0..bytes.len()).rev() {
        let hex = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_hexdigit);
        if bytes[i] == b'%' && hex(i + 1) && hex(i + 2) {
            s.replace_range(i..=i, "_");
        }
    }
    while s.encode_utf16().count() > 48 {
        s.pop();
    }
    let mut s = s.trim_end_matches(['.', ' ', '~']).to_owned();
    if s.starts_with('.') {
        s.replace_range(..1, "_");
    }
    let lower = s.to_lowercase();
    let ignored = [
        "msgfilterrules.dat",
        "rules.dat",
        "filterlog.html",
        "junklog.html",
        "rulesbackup.dat",
        "popstate.dat",
        "sort.dat",
        "mailfilt.log",
        "filters.js",
    ];
    if ignored.contains(&lower.as_str())
        || lower.starts_with("feeds.")
        || lower.starts_with("feeditems")
        || [".snm", ".toc", ".mozmsgs", ".sbd", ".msf"].iter().any(|e| lower.ends_with(e))
    {
        s.push('_');
    }
    if s.is_empty() {
        s.push_str("Other");
    }
    s
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    path.with_file_name(name)
}

fn subfolders_of(mbox: &Path) -> PathBuf {
    with_suffix(mbox, ".sbd")
}

/// Thunderbird cannot open longer paths on Windows. The index file next to a folder needs four more characters.
const MAX_PATH: usize = if cfg!(windows) { 250 } else { 900 };

fn path_len(p: &Path) -> usize {
    p.to_string_lossy().encode_utf16().count()
}

/// Creates empty mbox files for a folder tree. The file system decides which names are taken, because it knows
/// best what it considers equal.
struct Tree {
    root: PathBuf,
    /// How much longer the final path is than the present one
    extra: usize,
    files: HashMap<Vec<String>, PathBuf>,
}

impl Tree {
    fn folder(&mut self, names: &[String]) -> Result<PathBuf> {
        if let Some(p) = self.files.get(names) {
            return Ok(p.clone());
        }
        let name = folder_name(names.last().map_or("", String::as_str));
        let mut dir = match names {
            [] | [_] => self.root.clone(),
            [parents @ .., _] => subfolders_of(&self.folder(parents)?),
        };
        // 3 for a number
        if path_len(&dir.join(&name)) + self.extra + ".sbd".len() + 3 > MAX_PATH {
            dir = self.root.clone();
        }
        fs::create_dir_all(&dir).with_context(|| format!("cannot create '{}'", dir.display()))?;
        for n in 1.. {
            let path = dir.join(if n == 1 { name.clone() } else { format!("{name} {n}") });
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => {
                    self.files.insert(names.to_vec(), path.clone());
                    return Ok(path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("cannot create '{}'", path.display())),
            }
        }
        unreachable!()
    }
}

/// Remove folders without mail and without subfolders. Returns whether nothing is left.
fn prune(dir: &Path) -> io::Result<bool> {
    let mut empty = true;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        let sbd = subfolders_of(&entry.path());
        let childless = !sbd.is_dir() || prune(&sbd)?;
        if childless && entry.metadata()?.len() == 0 {
            fs::remove_file(entry.path())?;
        } else {
            empty = false;
        }
    }
    if empty {
        fs::remove_dir(dir)?;
    }
    Ok(empty)
}

// ---------------------------------------------------------------- import

/// An import in progress. Dropping it removes everything it has written.
pub struct Import {
    profile: PathBuf,
    /// Directory of the account
    dir: PathBuf,
    create_account: bool,
    // Fields are dropped in this order: the lock comes last
    staging: Staging,
    _lock: ProfileLock,
}

struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub const RUNNING: &str = "Thunderbird is open. Close it, then try again";

impl Import {
    /// Lock the profile and prepare the account with the given server key.
    pub fn begin(profile: &Path, server: &str) -> Result<Self> {
        let Some(lock) = ProfileLock::acquire(profile)? else { bail!(RUNNING) };
        // Thunderbird may have changed its settings since they were shown
        let prefs = Prefs::read(profile)?;
        let account = accounts(profile, &prefs)
            .into_iter()
            .find(|a| a.server == server)
            .ok_or_else(|| anyhow!("the account no longer exists in Thunderbird"))?;
        ensure!(account.kind != Kind::Imap, "'{}' keeps its mail on a server", account.name);
        if let Some(reason) = account.unsupported {
            bail!("'{}' {reason}", account.name);
        }
        let dir = account.dir;
        let create_account = account.server == NEW_LOCAL_FOLDERS;
        // Outside of the profile, a missing directory can mean that its drive is disconnected
        ensure!(
            dir.starts_with(profile) || dir.is_dir() || dir.parent().is_some_and(Path::is_dir),
            "the folder '{}' of the account does not exist",
            dir.display()
        );
        fs::create_dir_all(&dir).with_context(|| format!("cannot create '{}'", dir.display()))?;
        let staging = dir.join(STAGING);
        // Left behind by a crash. The lock ensures that no other import is using it.
        if staging.exists() {
            fs::remove_dir_all(&staging).with_context(|| format!("cannot remove '{}'", staging.display()))?;
        }
        fs::create_dir(&staging).with_context(|| format!("cannot write to '{}'", dir.display()))?;
        Ok(Import { profile: profile.to_owned(), dir, create_account, staging: Staging(staging), _lock: lock })
    }

    /// Directory of the account, to check its free space
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn tree(&self) -> PathBuf {
        self.staging.0.join("mail")
    }

    /// An empty file for every folder
    pub fn files(&self, folders: &[Folder]) -> Result<Vec<PathBuf>> {
        let root = self.tree();
        let extra = path_len(&self.dir.join(format!("{IMPORT_NAME} 999.sbd"))).saturating_sub(path_len(&root));
        let mut tree = Tree { root, extra, files: HashMap::new() };
        folders.iter().map(|f| tree.folder(&f.names)).collect()
    }

    /// Make the mail visible to Thunderbird. `size` is the expected size of all files. Returns the new folder's name.
    pub fn commit(self, size: u64) -> Result<String> {
        let tree = self.tree();
        let found = total_size(&tree).context("cannot check the result")?;
        ensure!(found == size, "the written files have {found} bytes instead of {size}");
        prune(&tree).context("cannot remove empty folders")?;

        let name = self.free_name()?;
        let mbox = self.dir.join(&name);
        let sbd = subfolders_of(&mbox);
        let failed = || format!("cannot create '{}'", mbox.display());
        fs::rename(&tree, &sbd).with_context(failed)?;
        let done = OpenOptions::new().write(true).create_new(true).open(&mbox).with_context(failed).and_then(|_| {
            if self.create_account {
                add_local_folders(&self.profile).inspect_err(|_| drop(fs::remove_file(&mbox)))?;
            }
            Ok(())
        });
        if let Err(e) = done {
            // Back to where it gets removed
            let _ = fs::rename(&sbd, &tree);
            return Err(e);
        }
        Ok(name)
    }

    fn free_name(&self) -> Result<String> {
        let entries = fs::read_dir(&self.dir).with_context(|| format!("cannot read '{}'", self.dir.display()))?;
        let mut taken = HashSet::new();
        for e in entries {
            taken.insert(e?.file_name().to_string_lossy().to_lowercase());
        }
        let free = |name: &String| {
            let name = name.to_lowercase();
            ["", ".sbd", ".msf"].iter().all(|e| !taken.contains(&format!("{name}{e}")))
        };
        (1..)
            .map(|n| if n == 1 { IMPORT_NAME.to_owned() } else { format!("{IMPORT_NAME} {n}") })
            .find(free)
            .ok_or_else(|| anyhow!("no free name"))
    }
}

fn total_size(dir: &Path) -> io::Result<u64> {
    let mut sum = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        sum += if entry.file_type()?.is_dir() { total_size(&entry.path())? } else { entry.metadata()?.len() };
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_lines() {
        let p = |s| parse_pref(s);
        let kv = |k: &str, v: &str| Some((k.to_owned(), v.to_owned()));
        assert_eq!(p(r#"user_pref("a.b", "x \"y\" \\ \u0159\x41");"#), kv("a.b", "x \"y\" \\ řA"));
        assert_eq!(p(r#"user_pref("n", 12);"#), kv("n", "12"));
        assert_eq!(p(r#"user_pref("t", true);  "#), kv("t", "true"));
        assert_eq!(p("// user_pref"), None);
        assert_eq!(p(r#"user_pref("broken"#), None);
        assert_eq!(p(r#"user_pref("a", "\u12"#), None);
    }

    #[test]
    fn folder_names_thunderbird_accepts() {
        for (name, expected) in [
            ("Inbox", "Inbox"),
            ("Odeslaná pošta", "Odeslaná pošta"),
            ("A/B: C#1; x", "A_B_ C_1_ x"),
            (".hidden", "_hidden"),
            ("backup~", "backup"),
            ("100% %41 %zz", "100% _41 %zz"),
            ("mail.SBD", "mail.SBD_"),
            ("Sort.dat", "Sort.dat_"),
            ("feeds.json", "feeds.json_"),
            ("~", "Other"),
            ("", "Other"),
            ("CON", "_CON"),
        ] {
            assert_eq!(folder_name(name), expected);
        }
        assert!(folder_name(&"📬".repeat(80)).encode_utf16().count() <= 48);
    }
}
