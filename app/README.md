# Desktop app

Converts a PST or OST file and adds the mail to Thunderbird, or saves it as mbox files. Built with GPUI and
[GPUI Kit](https://crates.io/crates/gpui-kit).

```
cargo run -p pst2mbox-app --profile app
```

It needs Rust 1.101 or later. On Linux it also needs a Vulkan driver, and these packages to build:
`libfontconfig-dev libwayland-dev libx11-xcb-dev libxkbcommon-x11-dev`.

| File | Purpose |
|---|---|
| `src/main.rs` | Start, window, fonts, colours |
| `src/model.rs` | State, checks before the start, background work |
| `src/view.rs` | Everything visible |
| `packaging/macos.sh` | Makes the app bundle for macOS |

To test without touching your own mail, set `PST2MBOX_THUNDERBIRD_DIR` to a folder with a `profiles.ini` of a
throwaway profile. With `--features driver`, `GPUI_KIT_DRIVER=stdin` lets a script click and take screenshots.
Never release a build with that feature.

## Third-party material

- Figtree, SIL Open Font License, and TeX Gyre Adventor, GUST Font License. The licences are in `assets/fonts`.
- The Thunderbird logo is a trademark of the Mozilla Foundation. It only shows where the mail goes. pst2mbox is not
  affiliated with or endorsed by Mozilla.
