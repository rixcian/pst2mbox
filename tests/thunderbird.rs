//! Imports into artificial Thunderbird profiles.

mod common;

use common::{sample, Dir};
use pst2mbox::convert::{parse_date, Monitor, Options};
use pst2mbox::task::{run, Outcome, Target};
use pst2mbox::thunderbird::{is_running, profiles_in, Kind, Profile};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The library allows only one import at a time
static ONE: Mutex<()> = Mutex::new(());

const PREFS: &str = r#"// Mozilla User Preferences
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.account.account3.server", "server3");
user_pref("mail.account.account3.identities", "id3");
user_pref("mail.account.account4.server", "server4");
user_pref("mail.account.account5.server", "server5");
user_pref("mail.account.account6.server", "server6");
user_pref("mail.account.lastKey", 6);
user_pref("mail.accountmanager.accounts", "account1,account2,account3,account4,account5,account6");
user_pref("mail.identity.id1.useremail", "jiří@example.com");
user_pref("mail.identity.id3.useremail", "pop@example.com");
user_pref("mail.server.server1.directory-rel", "[ProfD]ImapMail/imap.example.com");
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server2.directory-rel", "[ProfD]Mail/Local Folders");
user_pref("mail.server.server2.hostname", "Local Folders");
user_pref("mail.server.server2.name", "Místní složky");
user_pref("mail.server.server2.type", "none");
user_pref("mail.server.server3.directory-rel", "[ProfD]Mail/pop.example.com");
user_pref("mail.server.server3.hostname", "pop.example.com");
user_pref("mail.server.server3.type", "pop3");
user_pref("mail.server.server4.deferred_to_account", "account2");
user_pref("mail.server.server4.hostname", "deferred.example.com");
user_pref("mail.server.server4.type", "pop3");
user_pref("mail.server.server5.hostname", "maildir.example.com");
user_pref("mail.server.server5.storeContractID", "@mozilla.org/msgstore/maildirstore;1");
user_pref("mail.server.server5.type", "pop3");
user_pref("mail.server.server6.hostname", "Feeds");
user_pref("mail.server.server6.type", "rss");
"#;

fn setup(name: &str, prefs: &str) -> (Dir, Profile) {
    let d = Dir::new(name);
    fs::write(
        d.0.join("profiles.ini"),
        "[Install1]\nDefault=Profiles/used.default\nLocked=1\n\n[Profile1]\nName=old\nIsRelative=1\nPath=Profiles/old\n\
         Default=1\n\n[Profile0]\nName=default\nIsRelative=1\nPath=Profiles/used.default\n\n[Profile2]\nName=new\n\
         IsRelative=1\nPath=Profiles/never-started\n",
    )
    .unwrap();
    for p in ["old", "used.default"] {
        fs::create_dir_all(d.0.join("Profiles").join(p)).unwrap();
        fs::write(d.0.join("Profiles").join(p).join("prefs.js"), prefs).unwrap();
    }
    let mut found = profiles_in(&d.0);
    assert_eq!(found.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["default", "old"]);
    (d, found.swap_remove(0))
}

fn import(d: &Dir, p: &Profile, server: &str, options: Options) -> Result<Outcome, String> {
    let input = d.pst(&sample(false, 1, false));
    let target = Target::Thunderbird { profile: p.dir.clone(), server: server.into() };
    run(Options { input, ..options }, &target, &Monitor::default()).map_err(|e| format!("{e:#}"))
}

/// Relative path -> content of all files, and `None` for directories
fn files(dir: &Path) -> BTreeMap<String, Option<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<String>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                out.insert(name, None);
                walk(root, &p, out);
            } else {
                out.insert(name, Some(fs::read_to_string(&p).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut out);
    }
    out
}

fn mail(p: &Profile) -> PathBuf {
    p.dir.join("Mail/Local Folders")
}

#[test]
fn finds_accounts() {
    let (_d, p) = setup("tb-accounts", PREFS);
    let found: Vec<_> = p.accounts.iter().map(|a| (a.name.as_str(), a.kind.clone(), a.unsupported.is_none())).collect();
    assert_eq!(
        found,
        [
            ("Místní složky", Kind::Local, true),
            ("jiří@example.com", Kind::Imap, true),
            ("pop@example.com", Kind::Pop, true),
            ("deferred.example.com", Kind::Pop, false),
            ("maildir.example.com", Kind::Pop, false),
        ]
    );
}

#[test]
fn imports_and_never_touches_existing_mail() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, p) = setup("tb-import", PREFS);
    fs::create_dir_all(mail(&p)).unwrap();
    for f in ["Inbox", "outlook IMPORT"] {
        fs::write(mail(&p).join(f), "precious").unwrap();
    }
    // Left behind by a crash
    fs::create_dir_all(mail(&p).join(".pst2mbox-import.partial/mail")).unwrap();
    fs::write(mail(&p).join(".pst2mbox-import.partial/mail/Inbox"), "half").unwrap();

    for n in [2, 3] {
        let o = import(&d, &p, "server2", Options::default()).unwrap();
        assert_eq!(o.place, format!("Outlook import {n}"));
        assert_eq!(o.summary.converted, 4);
    }
    let f = files(&mail(&p));
    assert_eq!(f["Inbox"].as_deref(), Some("precious"));
    assert_eq!(f["outlook IMPORT"].as_deref(), Some("precious"));
    assert_eq!(f["Outlook import 2"].as_deref(), Some(""));
    let names: Vec<_> = f.keys().filter(|k| k.starts_with("Outlook import 2.sbd/")).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    let inbox = f["Outlook import 2.sbd/Inbox"].as_ref().unwrap();
    assert_eq!(inbox.matches("\nX-Mozilla-Status: 0001\nX-Mozilla-Status2: 00000000\nSubject:").count(), 2);
    assert!(f.keys().any(|k| k.starts_with("Outlook import 2.sbd/Odeslan")));
    assert!(!f.keys().any(|k| k.contains("partial")));
    assert_eq!(fs::read_to_string(p.dir.join("prefs.js")).unwrap(), PREFS, "settings must not change");

    // Without mail in the period, folders are left out
    let from = Some(parse_date("2020-01-15", false).unwrap());
    let o = import(&d, &p, "server3", Options { from, ..Default::default() }).unwrap();
    assert_eq!((o.place.as_str(), o.summary.converted), ("Outlook import", 1));
    assert_eq!(files(&p.dir.join("Mail/pop.example.com")).len(), 3);
}

#[test]
fn failed_imports_leave_nothing() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, p) = setup("tb-failures", PREFS);
    fs::create_dir_all(mail(&p)).unwrap();
    fs::write(mail(&p).join("Inbox"), "precious").unwrap();
    let before = files(&mail(&p));

    let from = Some(parse_date("2030-01-01", false).unwrap());
    let e = import(&d, &p, "server2", Options { from, ..Default::default() }).err().unwrap();
    assert!(e.contains("no emails"), "{e}");
    for (server, message) in [
        ("server1", "on a server"),
        ("server4", "another account"),
        ("server5", "as a file"),
        ("x", "no longer exists"),
    ] {
        let e = import(&d, &p, server, Options::default()).err().unwrap();
        assert!(e.contains(message), "{e}");
    }
    let cancelled = Monitor::default();
    cancelled.cancel();
    let target = Target::Thunderbird { profile: p.dir.clone(), server: "server2".into() };
    let options = Options { input: d.0.join("in.pst"), ..Default::default() };
    assert!(run(options, &target, &cancelled).is_err());
    fs::write(d.0.join("in.pst"), "not a PST").unwrap();
    let options = Options { input: d.0.join("in.pst"), ..Default::default() };
    assert!(run(options, &target, &Monitor::default()).is_err());
    assert_eq!(files(&mail(&p)), before);
}

#[test]
fn creates_local_folders() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let prefs: String = PREFS
        .replace("account1,account2,", "account1,")
        .lines()
        .filter(|l| !l.contains("server2") && !l.contains("account.account2"))
        .map(|l| format!("{l}\r\n"))
        .collect();
    let (d, p) = setup("tb-create", &prefs);
    assert_eq!((p.accounts[0].name.as_str(), p.accounts[0].server.as_str()), ("Local Folders", ""));
    import(&d, &p, "", Options::default()).unwrap();
    assert_eq!(fs::read_to_string(p.dir.join("prefs.js.pst2mbox-backup")).unwrap(), prefs);
    let new = fs::read_to_string(p.dir.join("prefs.js")).unwrap();
    for l in prefs.lines().filter(|l| !l.contains("lastKey") && !l.contains("manager.accounts")) {
        assert!(new.contains(l), "lost: {l}");
    }
    assert!(new.contains("\"account1,account3,account4,account5,account6,account7\""), "{new}");
    assert_eq!(new.matches("mail.accountmanager.accounts").count(), 1);

    // The next import uses it
    let p = profiles_in(&d.0).swap_remove(0);
    assert_eq!((p.accounts[0].name.as_str(), p.accounts[0].server.as_str()), ("Local Folders", "server7"));
    assert_eq!(import(&d, &p, "server7", Options::default()).unwrap().place, "Outlook import 2");
    assert!(!p.dir.join("prefs.js.pst2mbox-backup2").exists());
}

/// Holds the lock the way Thunderbird does while `f` runs.
#[cfg(unix)]
fn while_locked(p: &Profile, f: impl FnOnce()) {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    // The lock belongs to a process, so it takes another one
    let script = "import fcntl,sys\nf=open(sys.argv[1],'w')\nfcntl.lockf(f,fcntl.LOCK_EX)\nprint('ok',flush=True)\nsys.stdin.read()";
    let mut child = Command::new("python3")
        .args(["-c", script])
        .arg(p.dir.join(".parentlock"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();
    f();
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// Holds the lock the way Thunderbird does while `f` runs.
#[cfg(windows)]
fn while_locked(p: &Profile, f: impl FnOnce()) {
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = fs::OpenOptions::new().write(true).share_mode(0).open(p.dir.join("parent.lock")).unwrap();
    f();
}

#[test]
fn refuses_while_thunderbird_runs() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, p) = setup("tb-running", PREFS);
    fs::write(p.dir.join(if cfg!(windows) { "parent.lock" } else { ".parentlock" }), "").unwrap();
    assert!(!is_running(&p.dir), "a lock file left behind means nothing");
    while_locked(&p, || {
        assert!(is_running(&p.dir));
        let e = import(&d, &p, "server2", Options::default()).err().unwrap();
        assert!(e.contains("Thunderbird is open"), "{e}");
        assert!(!mail(&p).exists());
    });
    assert!(!is_running(&p.dir));
    import(&d, &p, "server2", Options::default()).unwrap();
}

#[test]
fn writes_files_to_a_new_directory() {
    let d = Dir::new("tb-files");
    let input = d.pst(&sample(false, 1, false));
    let go = |one_file, attachments| {
        let target = Target::Files { parent: d.0.clone(), one_file, attachments };
        run(Options { input: input.clone(), ..Default::default() }, &target, &Monitor::default()).unwrap().place
    };
    let first = PathBuf::from(go(false, true));
    assert_eq!(first, d.0.join("in mbox"));
    assert!(first.join("Inbox.mbox").is_file() && first.join("attachments/Inbox/logo.png").is_file());
    let second = PathBuf::from(go(true, false));
    assert_eq!(second, d.0.join("in mbox 2"));
    assert_eq!(files(&second).keys().collect::<Vec<_>>(), ["in.mbox"]);
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 3);
}
