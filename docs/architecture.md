# How it works

| Module | Purpose |
|---|---|
| `main`, `wizard` | Command line and interactive mode |
| `convert` | Options, filters, worker threads, metadata |
| `ndb`, `ltp` | The PST file format: ANSI, Unicode and 4 KiB (OST 2013+) variants ([MS-PST]) |
| `store` | Folder tree, message lists, recovery of damaged folders |
| `message`, `rtf`, `text` | Reads one message: bodies, recipients, attachments, character sets |
| `mime` | Writes a message as MIME/mbox |
| `task` | Runs a whole conversion for the desktop app, and cleans up if it fails |
| `thunderbird` | Finds profiles and accounts, locks a profile, adds folders |
| `app/` | The desktop app, a separate package that uses all of this as a library |
| `output` | Ordered output from parallel workers, final renaming |

## Parallelism

The PST is memory-mapped and read without locks, so any number of threads can work on it. Each worker takes a batch
of 16 messages and converts it completely in memory. It then waits for its batch's turn, but only to reserve a
position in the output file; the writing itself happens in parallel again. The result is therefore byte-identical
for any number of threads. Batches that grow large are written in pieces, which limits memory use.

## Damaged files

Every offset and size in the file is checked before use. Blocks are verified against their checksums, and
mismatches are reported. If the message table of a folder is unreadable, its messages are found through the node
index instead. A message that cannot be read is counted, reported and reflected in the exit status, and the
conversion continues.

## Output

Output goes to `*.partial` files, which get their final names once complete. An interrupted run never damages an
existing file.

## Import into Thunderbird

Thunderbird keeps a folder as an mbox file, and its subfolders in a directory of the same name with `.sbd` appended.
The import takes the same lock as Thunderbird, so that only one of them can use the profile, and then reads the accounts
again. The mail is written into a hidden directory next to the account's folders, which Thunderbird ignores, and
moved to its final name at the end. It is therefore stored only once. Names that Thunderbird would not find again
are changed. If *Local Folders* does not exist, it is added to `prefs.js` after a backup to
`prefs.js.pst2mbox-backup`. A partial import that was left by a crash is removed by the next one.

## Tests

`tests/thunderbird.rs` imports into generated profiles. `tests/cli.rs` builds small PST files in all format and encryption variants and runs the real program on them,
including 150 randomly damaged files. `examples/hard_pst.rs` writes files of any size for benchmarks.

[MS-PST]: https://learn.microsoft.com/en-us/openspecs/office_file_formats/ms-pst/
