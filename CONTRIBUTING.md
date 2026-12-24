# Contributing

Bug reports and pull requests are welcome.

## Reporting a problem

Open an [issue](https://github.com/rixcian/pst2mbox/issues/new/choose) with the version (`pst2mbox --version`),
your system, the command and its complete output. **Never attach a real mailbox**: PST files contain private mail,
including deleted messages. The output of `--stats-only` shows folder names, so check it before posting.

## Making a change

You need [Rust](https://rustup.rs) 1.88 or later. Before opening a pull request, run what CI runs:

```
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

For the desktop app, add `-p pst2mbox-app` to the last two. It needs a newer Rust, see [app/README.md](app/README.md).

- [docs/architecture.md](docs/architecture.md) explains how the program is organised.
- Input files are untrusted. Reading code must never panic, loop forever or allocate whatever size a file claims.
- Add a test for every fixed bug. `tests/cli.rs` builds small PST files from scratch, so no real mail is needed.
- For performance work, compare before and after with a file from `cargo run --release --example hard_pst -- hard.pst`.
- Note changes that users will notice in [CHANGELOG.md](CHANGELOG.md).

## Releasing

1. Set the version in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and date the entry in `CHANGELOG.md`.
2. Commit, then push a matching tag, e.g. `v3.0.0`.

GitHub Actions tests and builds everything and publishes the release only if all of it succeeds.
