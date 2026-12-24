//! Interactive mode for users who start the program without arguments, e.g. by double-clicking it.

use crate::DISCLAIMER;
use pst2mbox::convert::{parse_date, Options};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// `Err` when the input ends
fn ask(prompt: &str) -> io::Result<String> {
    print!("{prompt}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line.trim().to_owned())
}

fn yes_no(prompt: &str, default: bool) -> io::Result<bool> {
    loop {
        match ask(&format!("{prompt} ({})", if default { "Y/n" } else { "y/N" }))?.to_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("  Please answer y or n."),
        }
    }
}

fn optional(prompt: &str) -> io::Result<Option<String>> {
    Ok(Some(ask(prompt)?).filter(|s| !s.is_empty()))
}

/// Terminals quote (Windows) or backslash-escape (macOS, Linux) dropped files.
fn clean_path(s: &str) -> PathBuf {
    let t = s.trim().trim_matches(['"', '\'']);
    if cfg!(windows) || t.len() != s.trim().len() {
        return t.into();
    }
    let raw = PathBuf::from(t);
    if raw.exists() {
        return raw;
    }
    let mut out = String::new();
    let mut chars = t.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
    }
    out.into()
}

fn optional_path(prompt: &str) -> io::Result<Option<PathBuf>> {
    Ok(optional(prompt)?.map(|s| clean_path(&s)))
}

fn date(prompt: &str, upper: bool) -> io::Result<Option<chrono::DateTime<chrono::Utc>>> {
    loop {
        let Some(s) = optional(&format!("{prompt} (YYYY-MM-DD)"))? else { return Ok(None) };
        match parse_date(&s, upper) {
            Ok(d) => return Ok(Some(d)),
            Err(e) => println!("  {e}"),
        }
    }
}

/// Collect all options; `None` if the user decides not to start.
pub fn collect() -> io::Result<Option<Options>> {
    println!("pst2mbox {} - Outlook PST/OST to mbox\n\n{DISCLAIMER}\n", env!("CARGO_PKG_VERSION"));
    println!("  1) Convert PST/OST to mbox\n  2) Show statistics only\n  3) Dry run (read everything, write nothing)");
    let mode = loop {
        match ask("Choose 1, 2 or 3 [1]")?.as_str() {
            "" | "1" => break 1,
            "2" => break 2,
            "3" => break 3,
            _ => {}
        }
    };
    let mut o = Options { stats_only: mode == 2, dry_run: mode == 3, ..Default::default() };
    o.input = loop {
        let p = clean_path(&ask("PST/OST file (you can drag & drop it here)")?);
        if p.is_file() {
            break p;
        }
        println!("  File not found: {}", p.display());
    };
    if mode == 2 {
        return Ok(Some(o));
    }
    if mode == 1 {
        o.split_folders = yes_no("One .mbox file per Outlook folder?", false)?;
        let default = if o.split_folders {
            let stem = o.input.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            o.input.with_file_name(format!("{stem}_folders"))
        } else {
            o.input.with_extension("mbox")
        };
        let what = if o.split_folders { "Output directory" } else { "Output file" };
        o.output = Some(optional_path(&format!("{what} [{}]", default.display()))?.unwrap_or(default));
    }
    if yes_no("Configure advanced options (filters, attachments, metadata)?", false)? {
        println!("\nFilters (leave empty to skip)");
        o.from = date("Only emails on or after", false)?;
        o.to = date("Only emails on or before", true)?;
        o.folder = optional("Only folders whose name contains")?;
        o.sender = optional("Only from sender (name or address)")?;
        o.recipient = optional("Only to recipient (name or address)")?;
        o.search = optional("Only with keyword in subject or body")?;
        if mode == 1 {
            println!("\nExtras (leave empty to skip)");
            o.attachments_dir = optional_path("Directory to save attachments to")?;
            o.csv = optional_path("Metadata CSV file")?;
            o.json = optional_path("Metadata JSON file")?;
        }
        o.include_orphans = yes_no("Include orphaned (deleted) items?", false)?;
    }
    println!();
    Ok(yes_no("Start now?", true)?.then_some(o))
}

pub fn pause() {
    let _ = ask("\nPress Enter to exit");
}
