//! End-to-end tests: builds small PST files from scratch and runs the real program on them.

mod common;

use common::{big_file, sample, Dir};
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(args: &[&dyn AsRef<std::ffi::OsStr>]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pst2mbox"));
    args.iter().for_each(|a| {
        c.arg(a);
    });
    c.stdin(Stdio::null()).output().unwrap()
}

fn ok(o: Output) -> Output {
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    o
}

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.as_ref().display()))
}

fn b64(data: &[u8]) -> String {
    let s = base64_simd::STANDARD.encode_to_string(data);
    s.as_bytes().chunks(76).map(|l| format!("{}\n", std::str::from_utf8(l).unwrap())).collect()
}

fn count(s: &str) -> usize {
    s.lines().filter(|l| l.starts_with("From ")).count()
}

// ---------------------------------------------------------------- tests

#[test]
fn converts_every_format_and_encryption() {
    let mut outputs = vec![];
    for (ansi, crypt) in [(false, 0), (false, 1), (false, 2), (true, 0), (true, 1), (true, 2)] {
        let d = Dir::new(&format!("formats-{ansi}-{crypt}"));
        let pst = d.pst(&sample(ansi, crypt, false));
        let out = d.0.join("out.mbox");
        let o = ok(run(&[&pst, &out]));
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(err.contains("folder 'Broken' is damaged"), "{err}");
        assert!(!err.contains("checksum"), "{err}");
        outputs.push(read(&out));
    }
    assert!(outputs.iter().all(|o| *o == outputs[0]));

    let m = &outputs[0];
    assert!(m.is_ascii());
    assert_eq!(count(m), 4);
    assert!(m.lines().all(|l| l.len() <= 998));
    // Table order, not id order
    assert!(m.starts_with("From karel.iv@pst-archive.local Sat Jan 11 00:00:00 2020\n"));

    for expected in [
        // received mail
        "Subject: =?utf-8?b?UMWZw61sb2hh?=\n",
        "From: =?utf-8?b?SmnFmcOt?= <jiri@example.cz>\n",
        "Date: Wed, 01 Jan 2020 00:00:00 +0000\n",
        "To: \"Doe, John\" <john@example.com>, petr@example.cz\n",
        "Message-ID: <orig-1@example.cz>\n",
        "X-Folder: Inbox\n",
        &b64("Dobrý den\r\nFrom here on\r\n".as_bytes()),
        &b64("<p>Dobrý <img src=\"cid:logo@1\"></p>".as_bytes()),
        "Content-Type: application/pdf\n",
        "filename*=utf-8''p%C5%99ehled.pdf\n",
        &b64(&big_file()),
        "Content-Type: multipart/related;",
        "Content-Disposition: inline;\n filename=\"logo.png\"\nContent-ID: <logo@1>\n",
        // RTF mail and its attachment
        "Subject: =?utf-8?b?UMWZZWRtxJt0?=\n",
        "From: \"Karel IV\" <karel.iv@pst-archive.local>\n",
        &b64("Ahoj 📱 světe\n".as_bytes()),
        "Content-Type: message/rfc822\nContent-Disposition: attachment;\n filename=\"Inner.eml\"\n\nSubject: FW: Inner\n",
        &b64(b"inner body"),
        // sent mail
        "From: \"Me\" <me@example.com>\n",
        "To: \"Alice\" <alice@example.com>\n",
        "Cc: =?utf-8?b?xb1vZmll?= <zofie@example.cz>\n",
        "Bcc: bcc@example.com\n",
        "Date: Tue, 21 Jan 2020 00:00:00 +0000\n",
        "Subject: Rescued\n",
        "KE5vIG1lc3NhZ2UgYm9keSk=\n",
    ] {
        assert!(m.contains(expected), "missing: {expected}\n{m}");
    }
    assert!(!m.contains("Subject: inner\n"));
}

#[test]
fn existing_files_are_protected_and_replaced() {
    let d = Dir::new("overwrite");
    let pst = d.pst(&sample(false, 1, false));
    let out = d.0.join("out.mbox");
    fs::write(&out, "precious").unwrap();
    let o = run(&[&pst, &out]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--overwrite"));
    assert_eq!(read(&out), "precious");
    for _ in 0..2 {
        ok(run(&[&pst, &out, &"-y", &"-q"]));
        assert_eq!(count(&read(&out)), 4);
    }
    assert!(!run(&[&pst, &pst, &"-y"]).status.success(), "input must not be overwritten");
    assert_eq!(fs::read(&pst).unwrap(), sample(false, 1, false));
    assert!(!d.0.join("out.mbox.partial").exists());
}

#[test]
fn split_folders_metadata_and_attachments() {
    let d = Dir::new("extras");
    let pst = d.pst(&sample(false, 1, false));
    let (dir, csv, json, att) = (d.0.join("split"), d.0.join("m.csv"), d.0.join("m.json"), d.0.join("att"));
    for _ in 0..2 {
        let a: [&dyn AsRef<std::ffi::OsStr>; 12] = [
            &pst,
            &dir,
            &"-y",
            &"--split-folders",
            &"--include-orphans",
            &"-j3",
            &"--metadata-csv",
            &csv,
            &"--metadata-json",
            &json,
            &"--extract-attachments",
            &att,
        ];
        ok(run(&a));
    }
    assert_eq!(count(&read(dir.join("Inbox.mbox"))), 2);
    assert_eq!(count(&read(dir.join("Odeslaná_pošta.mbox"))), 1);
    assert_eq!(count(&read(dir.join("Broken.mbox"))), 1);
    assert_eq!(count(&read(dir.join("Recovered_Orphans.mbox"))), 1);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);

    assert_eq!(fs::read(att.join("Inbox/přehled.pdf")).unwrap(), big_file());
    assert!(read(att.join("Inbox/Inner.eml")).starts_with("Subject: FW: Inner\n"));
    assert_eq!(fs::read_dir(att.join("Inbox")).unwrap().count(), 3, "a second run must not duplicate files");

    let c = read(&csv);
    assert_eq!(c.lines().count(), 6);
    assert!(c.contains("Odeslaná/pošta,\"Sent, \"\"quoted\"\"\",\"\"\"Me\"\" <me@example.com>\""), "{c}");
    assert!(c.contains(",2,přehled.pdf; logo.png\r\n"), "{c}");
    let j = read(&json);
    assert!(j.starts_with("[\n  {\n    \"folder\": \"Inbox\",\n    \"subject\": \"Předmět\""), "{j}");
    assert!(j.contains("\"attachments\": [\n      \"přehled.pdf\",\n      \"logo.png\"\n    ]\n  },\n"), "{j}");
    assert!(j.ends_with("  }\n]\n"));
    assert_eq!(j.matches("\"message_id\"").count(), 5);
}

#[test]
fn filters() {
    let d = Dir::new("filters");
    let pst = d.pst(&sample(false, 1, false));
    let cases: [(&[&str], usize); 9] = [
        (&["--folder", "inBOX"], 2),
        (&["--from-date", "2020-01-02"], 2),
        (&["--to-date", "2020-01-11"], 3), // includes the whole day
        (&["--from-date", "2020-01-11", "--to-date", "2020-01-20"], 1),
        (&["--sender", "JIŘÍ"], 1),
        (&["--recipient", "zofie@"], 1),
        (&["--search", "Needle"], 1),
        (&["--search", "no such text"], 0),
        (&["--include-orphans"], 5),
    ];
    for (args, expected) in cases {
        let out = d.0.join("out.mbox");
        let mut a: Vec<&dyn AsRef<std::ffi::OsStr>> = vec![&pst, &out, &"-y"];
        args.iter().for_each(|x| a.push(x));
        ok(run(&a));
        assert_eq!(count(&read(&out)), expected, "{args:?}");
    }
    assert_eq!(run(&[&pst, &"out", &"--from-date", &"yesterday"]).status.code(), Some(2));
}

#[test]
fn stats_and_dry_run_write_nothing() {
    let d = Dir::new("stats");
    let pst = d.pst(&sample(true, 1, false));
    let o = ok(run(&[&pst, &"--stats-only"]));
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(s.contains("Total messages:        4") && s.contains("2  Inbox") && s.contains("1 orphaned"), "{s}");
    let o = ok(run(&[&pst, &d.0.join("x.mbox"), &"--dry-run"]));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Messages converted: 4"));
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
}

#[test]
fn reports_unreadable_messages() {
    let d = Dir::new("unreadable");
    let pst = d.pst(&sample(false, 1, true));
    let out = d.0.join("out.mbox");
    let o = run(&[&pst, &out]);
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(err.contains("1 message(s) could not be read") && err.contains("INCOMPLETE"), "{err}");
    assert_eq!(count(&read(&out)), 4);
}

#[test]
fn survives_random_damage() {
    let d = Dir::new("damage");
    let good = sample(false, 1, false);
    let used = good.len() - 0x4400;
    let mut seed = 12345u64;
    let mut rnd = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    for round in 0..150 {
        let mut bad = good.clone();
        for _ in 0..1 + round % 40 {
            bad[0x4400 + rnd(used)] = rnd(256) as u8;
        }
        if round % 10 == 9 {
            bad.truncate(0x4400 + rnd(used));
        }
        let pst = d.pst(&bad);
        let o = run(&[&pst, &d.0.join("out.mbox"), &"-y", &"-j2"]);
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(matches!(o.status.code(), Some(0 | 1)), "round {round}: {:?} {err}", o.status);
        assert!(!err.contains("panicked"), "round {round}: {err}");
    }
}
