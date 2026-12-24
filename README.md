<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo-light.svg" alt="pst2mbox" height="96">
  </picture>
</h1>

**Convert Outlook PST and OST files to mbox, on all CPU cores.**

[![CI](https://github.com/rixcian/pst2mbox/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/rixcian/pst2mbox/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/rixcian/pst2mbox)](https://github.com/rixcian/pst2mbox/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/rixcian/pst2mbox/total)](https://github.com/rixcian/pst2mbox/releases)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange)](https://rustup.rs)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-informational)](#install)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

</div>

<div align="center"><img src="docs/app.png" alt="The desktop app: choosing a Thunderbird account, and the finished import" width="960"></div>

pst2mbox comes as a desktop app that puts your mail straight into Thunderbird, and as a command line program. It turns
Outlook archives into mbox files, which Thunderbird, Apple Mail and most other mail programs can import. It never
modifies the PST, and Outlook is not needed.

- **Fast:** a 47.5 GB mailbox took 3 minutes on a laptop ([benchmark](#benchmark))
- **Complete:** HTML, plain text and RTF bodies, attachments, attached emails, original headers, and old character sets
- **All formats:** Outlook 97–2002 (ANSI), Outlook 2003 and later (Unicode), and OST files of Outlook 2013 and later
- **Robust:** verifies checksums, recovers mail from damaged folders, and tells you if anything could not be read
- **Flexible:** filter by date, folder, sender, recipient or text; split by folder; export attachments, CSV or JSON

## Install

Download the file for your system from the [latest release](https://github.com/rixcian/pst2mbox/releases/latest):

| System | Desktop app | Command line |
|---|---|---|
| Windows 10/11 | `pst2mbox-app-windows-x64.exe` | `pst2mbox-windows-x64.exe` |
| macOS, Apple Silicon | `pst2mbox-app-macos-arm64.zip` | `pst2mbox-macos-arm64` |
| macOS, Intel | `pst2mbox-app-macos-x64.zip` | `pst2mbox-macos-x64` |
| Linux, x86-64 | `pst2mbox-app-linux-x64.tar.gz` | `pst2mbox-linux-x64` |
| Linux, ARM64 | | `pst2mbox-linux-arm64` |

The programs are not signed. On Windows, choose *More info → Run anyway* if SmartScreen warns you. On macOS and
Linux, run `chmod +x` on the command line program first; if macOS blocks a program, run
`xattr -dr com.apple.quarantine` on it.

To build the app, see [app/README.md](app/README.md). Build the command line program with [Rust](https://rustup.rs)
1.88 or later:

```
cargo install --locked --git https://github.com/rixcian/pst2mbox
```

## Desktop app

1. Drop your PST or OST file into the window.
2. Choose a Thunderbird account and which emails you want, or choose *Just the files*.
3. Press *Convert*. The mail appears in Thunderbird in a new folder, *Outlook import*, with all subfolders.

The app is careful with your mail:

- It refuses to import while Thunderbird is open, and Thunderbird cannot start during the import.
- It only adds a new folder. Existing mail is never changed, and a second import gets its own folder.
- It checks the free space first, and stops while 1 GB is still free if the mail turns out larger than expected.
- Nothing appears in Thunderbird until the import is complete. If you cancel, everything it wrote is removed.
- It never needs or reads your passwords.

Mail for an IMAP account goes to *Local Folders* first, because only Thunderbird itself can upload it. Drag the folders
to the account there. Exchange accounts in Thunderbird cannot be selected.

## Command line

Start it without arguments, for example by double-clicking, and it asks for everything. Or use the command line:

```sh
pst2mbox archive.pst output.mbox                      # everything into one file
pst2mbox --split-folders archive.pst folders/         # one mbox file per Outlook folder
pst2mbox --stats-only archive.pst                     # just list folders and message counts
pst2mbox --from-date 2024-01-01 --folder Inbox archive.pst inbox.mbox
pst2mbox --extract-attachments files/ --metadata-csv mails.csv archive.pst output.mbox
```

| Option | |
|---|---|
| `--split-folders` | Write a separate mbox file for every folder |
| `--from-date`, `--to-date` | Only emails in this period (`YYYY-MM-DD`, UTC, inclusive) |
| `--folder`, `--sender`, `--recipient`, `--search` | Only emails containing this text in the respective place |
| `--extract-attachments DIR` | Also save attachments as files |
| `--metadata-csv FILE`, `--metadata-json FILE` | Write a table of all converted emails |
| `--include-orphans` | Include items that belong to no folder, e.g. deleted ones |
| `--dry-run`, `--stats-only` | Convert without writing, or only count |
| `-j N` | Number of threads (default: one per CPU core) |
| `-y` | Replace existing output files without asking |

`pst2mbox --help` lists everything. The exit status is 0 if everything was converted, 1 if it failed or something
could not be read, and 2 for wrong usage.

The output needs about as much free disk space as the PST, or up to 1.4 times as much if it consists mostly of
attachments. Keep the PST until you have checked the result.

### Import into Thunderbird

The desktop app does this for you. With the command line program, convert with `--split-folders`, install the add-on
*ImportExportTools NG*, right-click *Local Folders* and import the mbox files. Large files are quicker to copy: close
Thunderbird, then put them without the `.mbox` ending into `Mail/Local Folders` in your profile folder.

## Benchmark

**14.43 GB with 25,000 emails and 58,372 attachments in 33 seconds, on a laptop.** A real mailbox of 47.50 GB with
94,821 emails took 3 minutes. Every email could be read in all runs.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/benchmark-speed-dark.svg">
  <img src="docs/benchmark-speed-light.svg" alt="Conversion speed: Intel Core i9-13900H 447 MB/s and Apple M4 322 MB/s with the test file, Intel Core i9-13900H 271 MB/s with the real mailbox" width="880">
</picture>

| Computer | File | Emails | Time | Speed | Emails per second |
|---|---|--:|--:|--:|--:|
| Acer laptop, Intel Core i9-13900H | Test file, 14.43 GB | 25,000 | **33.1 s** | 447 MB/s | 755 |
| MacBook, Apple M4 | Test file, 14.43 GB | 25,000 | **45.9 s** | 322 MB/s | 545 |
| Acer laptop, Intel Core i9-13900H | Real mailbox, 47.50 GB | 94,821 | **3.0 min** | 271 MB/s | about 530 |

One run each with the command line program, reading from and writing to the same internal SSD. The Acer has 14 cores,
32 GB of memory and Windows 11, and pst2mbox used at most 1.7 GB of memory there. The MacBook has 10 cores, 24 GB and
macOS 26.

### The test file

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/benchmark-contents-dark.svg">
  <img src="docs/benchmark-contents-light.svg" alt="The test file contains 25,000 emails, 58,372 attachments with 13.4 GB of data, 166 folders up to 10 levels deep, 3,853 emails attached to other emails, and 273,966 recipients" width="880">
</picture>

The file is generated, and made to be hard to convert:

- 80% of the message bodies exist only as compressed RTF, half of those with HTML wrapped inside
- Text in Czech, Russian, Japanese and Chinese, in older character sets
- Emails attached to emails, up to four deep, and some emails with up to 250 recipients
- Encrypted with Outlook's "high" encryption, which has to be undone byte by byte

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/benchmark-attachments-dark.svg">
  <img src="docs/benchmark-attachments-light.svg" alt="Attachments by size: under 6 KB 32,620 files with 0.1 GB, 20 to 400 KB 18,566 files with 3.6 GB, 1 to 4 MB 3,170 files with 7.7 GB, 5 to 20 MB 163 files with 2.0 GB" width="880">
</picture>

The chart shows the 54,519 attached files; the other 3,853 attachments are emails. Recipients and message bodies
include those of attached emails.

### Try it yourself

This writes the same test file and converts it. pst2mbox prints the time and speed at the end. You need about 36 GB
of free space.

```
cargo run --release --example hard_pst -- hard.pst 25000
cargo run --release -- hard.pst hard.mbox
```

The disk is usually the limit. If possible, read from and write to different drives. On a fast SSD, more threads
than cores (`-j 32`) can help a little. On a mechanical hard disk, try `-j 2`.

## Limitations

- Only mail-like items are useful in mbox. Contacts, calendars and tasks have no equivalent there.
- Files protected by Windows Information Protection cannot be read.
- The ANSI format has been tested only with generated files so far.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), and [docs/architecture.md](docs/architecture.md) for how the program works.
Report vulnerabilities as described in [SECURITY.md](SECURITY.md).

## Credits and license

The options and the interactive mode follow the Python program
[spheppner/pst2mbox](https://github.com/spheppner/pst2mbox); the code was written from scratch in Rust. The
[changelog](CHANGELOG.md) lists the differences. This project is independent of the Python program and of Microsoft.

[MIT](LICENSE)
