# Changelog

This project follows [Semantic Versioning](https://semver.org) and the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [3.0.0] - Unreleased

First version written in Rust. It keeps the options of the Python program
[spheppner/pst2mbox](https://github.com/spheppner/pst2mbox) 2.0.2, which it continues in version number only.

### Added

- Desktop app that converts a file and imports it into a Thunderbird account
- Conversion on all CPU cores, with output that is identical for any number of threads
- Own reader for ANSI, Unicode and 4 KiB (OST 2013+) files, with checksum verification
- Recovery of messages from folders whose message table is damaged
- Attached emails as `message/rfc822`
- Original HTML of mail that is stored as RTF
- Recipients, addresses and message ids of mail without internet headers
- Benchmark script and a generator for test files that are hard to convert

### Changed compared with the Python program

- `--overwrite` replaces the output instead of appending to it
- `--to-date` includes the whole day
- Output is written to `*.partial` files and renamed once complete

[3.0.0]: https://github.com/rixcian/pst2mbox/releases/tag/v3.0.0
