//! Desktop app of pst2mbox: converts a PST and adds the mail to Thunderbird.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod model;
mod view;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use model::Model;
use std::borrow::Cow;

actions!(pst2mbox, [Quit]);

/// The app's own pictures, and the icons of the components
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let bytes: &[u8] = match path {
            "mark-body.svg" => include_bytes!("../assets/mark-body.svg"),
            "mark-flap.svg" => include_bytes!("../assets/mark-flap.svg"),
            "letter.svg" => include_bytes!("../assets/letter.svg"),
            "pst.svg" => include_bytes!("../assets/pst.svg"),
            "thunderbird.png" => include_bytes!("../assets/thunderbird.png"),
            _ => return gpui_kit::assets::Assets.load(path),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

fn fonts() -> Vec<Cow<'static, [u8]>> {
    let fonts: [&[u8]; 5] = [
        include_bytes!("../assets/fonts/Figtree-Regular.ttf"),
        include_bytes!("../assets/fonts/Figtree-Medium.ttf"),
        include_bytes!("../assets/fonts/Figtree-SemiBold.ttf"),
        include_bytes!("../assets/fonts/Figtree-Bold.ttf"),
        include_bytes!("../assets/fonts/TeXGyreAdventor-Bold.otf"),
    ];
    fonts.into_iter().map(Cow::Borrowed).collect()
}

/// Colors of the few ready-made components: calendar and switch
fn theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = view::FONT.into();
    theme.radius = px(12.);
    let c = &mut theme.colors;
    c.background = rgb(0x0a2fc4).into();
    c.popover = rgb(0x0b249c).into();
    c.border = rgba(0xffffff33).into();
    c.input = rgba(0xffffff00).into();
    c.primary = rgb(view::FOCUS).into();
    c.primary_hover = rgb(0x9fdcff).into();
    c.primary_active = rgb(0x9fdcff).into();
    c.primary_foreground = rgb(view::INK).into();
    c.accent = rgba(0xffffff26).into();
    c.muted_foreground = rgb(0xc5d6ff).into();
    c.ring = rgb(view::FOCUS).into();
    c.switch = rgba(0x0000548c).into();
    c.switch_thumb = rgb(0xffffff).into();
    theme.tokens = gpui_kit::component::ThemeTokens::from(&theme.colors);
}

/// Whether the system is set to avoid animations
fn reduce_motion() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
        let mut animations = 1i32;
        // SAFETY: this parameter writes a BOOL to the given place
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animations).cast(), 0) };
        ok != 0 && animations == 0
    }
    #[cfg(not(windows))]
    {
        let (program, arguments, reduced): (_, &[&str], _) = if cfg!(target_os = "macos") {
            ("defaults", &["read", "com.apple.universalaccess", "reduceMotion"], "1")
        } else {
            ("gsettings", &["get", "org.gnome.desktop.interface", "enable-animations"], "false")
        };
        let answer = std::process::Command::new(program).args(arguments).output();
        answer.is_ok_and(|o| o.stdout.trim_ascii() == reduced.as_bytes())
    }
}

fn main() {
    application().with_assets(Assets).run(|cx| {
        gpui_kit::init(cx);
        cx.text_system().add_fonts(fonts()).expect("the fonts are valid");
        theme(cx);
        cx.set_reduce_motion(reduce_motion());
        cx.bind_keys([KeyBinding::new(if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" }, Quit, None)]);
        cx.set_menus(vec![Menu::new("pst2mbox").items([MenuItem::action("Quit pst2mbox", Quit)])]);
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let size = size(px(view::WIDTH), px(view::HEIGHT));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size, cx)),
            is_resizable: false,
            window_min_size: Some(size),
            app_id: Some("io.github.rixcian.pst2mbox".into()),
            titlebar: Some(TitlebarOptions {
                title: Some("pst2mbox".into()),
                traffic_light_position: Some(point(px(20.), px(20.))),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Model::new(window, cx)));
        cx.spawn(async move |cx| {
            let Ok((_, model)) = opened.await else {
                return cx.update(|cx| cx.quit());
            };
            cx.update(|cx| {
                cx.on_action(move |_: &Quit, cx| {
                    if model.update(cx, |m, _| m.may_close()) {
                        cx.quit();
                    }
                });
                cx.activate(true);
            });
        })
        .detach();
    });
}
