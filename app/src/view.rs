//! The window. Everything is placed in a fixed area of 960 × 640, as in the design.

use crate::model::{number, sentence, size_text, time_text, Choice, Model, Notice, Period, Step};
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Sizable, TitleBar};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pst2mbox::thunderbird::Kind;
use std::f32::consts::PI;
use std::time::Instant;

pub const WIDTH: f32 = 960.;
pub const HEIGHT: f32 = 640.;
pub const FONT: &str = "Figtree";
const TITLE_FONT: &str = "TeX Gyre Adventor";
pub const INK: u32 = 0x0215a0;
pub const FOCUS: u32 = 0x7fd0ff;
/// Background of everything that can be pressed but is not selected
const DEEP: u32 = 0x0000546b;
/// Share of the progress bar for the conversion, if an import follows
const CONVERSION: f32 = 90.;

fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(4)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn white(alpha: f32) -> Hsla {
    hsla(0., 0., 1., alpha)
}

fn stops(angle: f32, a: impl Into<Hsla>, b: impl Into<Hsla>) -> Background {
    linear_gradient(angle, linear_color_stop(a, 0.), linear_color_stop(b, 1.))
}

fn bright() -> Background {
    stops(180., rgb(0xffffff), rgb(0xd5ebff))
}

fn glow(color: Hsla, blur: f32, spread: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), color).blur_radius(px(blur)).spread_radius(px(spread))]
}

fn drop_shadow(y: f32, blur: f32, alpha: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(y), Hsla::from(rgb(0x000050)).opacity(alpha)).blur_radius(px(blur))]
}

fn place(x: f32, y: f32, w: f32, h: f32) -> Div {
    div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))
}

/// The base of all buttons: reachable by keyboard and named for screen readers
fn pressable(id: impl Into<ElementId>, label: impl Into<SharedString>, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .border_2()
        .border_color(white(0.))
        .when(enabled, |d| d.tab_index(0).cursor_pointer().focus_visible(|s| s.border_color(rgb(FOCUS))))
}

fn pill(id: &'static str, label: impl Into<SharedString>, main: bool, enabled: bool) -> Stateful<Div> {
    let label = label.into();
    pressable(id, label.clone(), enabled)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(50.))
        .px(px(if main { 28. } else { 20. }))
        .rounded(px(25.))
        .text_size(px(17.))
        .font_weight(if main { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
        .map(|d| match main {
            true => d.bg(bright()).text_color(rgb(INK)).shadow(drop_shadow(12., 30., 0.35)),
            false => d.bg(rgba(DEEP)),
        })
        .when(enabled, |d| d.hover(|s| s.opacity(0.88)).active(|s| s.opacity(0.75)))
        .when(!enabled, |d| d.opacity(0.5))
        .child(label)
}

/// One of several options that exclude each other
fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool, enabled: bool) -> Stateful<Div> {
    pressable(id, label, enabled)
        .role(Role::RadioButton)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .h(px(44.))
        .px(px(14.))
        .rounded(px(12.))
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .when(on, |d| d.bg(bright()).text_color(rgb(INK)))
        .when(enabled && !on, |d| d.hover(|s| s.bg(white(0.1))))
}

fn tray() -> Div {
    div().flex().gap(px(4.)).p(px(4.)).rounded(px(16.)).bg(rgba(DEEP))
}

fn title(size: f32) -> Div {
    div().font_family(TITLE_FONT).font_weight(FontWeight::BOLD).text_size(px(size)).line_height(relative(1.1))
}

impl Model {
    /// Seconds since the current step began
    fn t(&self) -> f32 {
        self.step_since.elapsed().as_secs_f32()
    }

    /// Content of a step slides in.
    fn rise(&self, d: Div, delay: f32, still: bool) -> Div {
        let k = if still { 1. } else { ease_out((self.t() - delay) / 0.8) };
        d.opacity(k).mt(px(22. * (1. - k)))
    }

    /// Update the progress on screen. Returns (percent, whether the import phase is shown).
    fn tick(&mut self, still: bool) -> (f32, bool) {
        let files = self.to_files;
        let Some(job) = &mut self.job else {
            return (if self.step == Step::Done { 100. } else { 0. }, false);
        };
        let (done, total) = job.monitor.progress();
        if total > 0 && done == total {
            job.finishing.get_or_insert_with(Instant::now);
        }
        let share = if files { 99. } else { CONVERSION };
        let target = match job.finishing {
            // How long the drive needs to store everything is unknown, so the rest gets slower and slower
            Some(since) if !files => mix(CONVERSION, 99.5, 1. - (-since.elapsed().as_secs_f32() / 1.2).exp()),
            Some(_) => share,
            None => share * done as f32 / total.max(1) as f32,
        };
        job.shown = if still { target } else { mix(job.shown, target, 0.15) };
        (job.shown, !files && job.finishing.is_some())
    }

    fn mark_pose(step: Step, importing: bool) -> [f32; 3] {
        match step {
            Step::Convert if importing => [136., 128., 170.],
            Step::Choose => [382., 104., 196.],
            Step::Setup => [95., 132., 200.],
            Step::Convert => [668., 128., 170.],
            Step::Done => [382., 94., 196.],
        }
    }

    fn mark(&self, importing: bool, over: bool, still: bool) -> Div {
        let (from, since) = match self.job.as_ref().and_then(|j| j.finishing) {
            Some(since) if importing => (Self::mark_pose(Step::Convert, false), since),
            // From the import, the mark comes back from the left
            _ => (Self::mark_pose(self.previous, self.previous == Step::Convert && !self.to_files), self.step_since),
        };
        let to = Self::mark_pose(self.step, importing);
        let k = if still { 1. } else { ease_out(since.elapsed().as_secs_f32() / 0.9) };
        let [x, mut y, size] = [0, 1, 2].map(|i| mix(from[i], to[i], k));
        let clock = self.started.elapsed().as_secs_f32();
        if !still && matches!(self.step, Step::Choose | Step::Setup) {
            y -= 5. * (1. - (2. * PI * clock / 5.).cos());
        }
        // Lands with a small bounce
        let t = self.t() / 0.9;
        let scale = if self.step == Step::Done && t < 1. && !still { 1. + 0.09 * (PI * t).sin() } else { 1. };
        let open = if self.step == Step::Convert || over { 1. } else { 0. };
        let open = if self.step == Step::Convert && !importing && !still { k } else { open };
        let unit = size / 250.;
        let shown = size * scale;
        let inset = (size - shown) / 2.;
        let picture = |path: &'static str| img(path).absolute().size(px(shown));
        place(x, y, size, size)
            .child(place(size * 0.3, size * 0.88, size * 0.46, 8.).rounded(px(4.)).shadow(glow(
                rgba(0x00004680).into(),
                30.,
                8.,
            )))
            .child(picture("mark-body.svg").left(px(inset)).top(px(inset)))
            .child(picture("mark-flap.svg").left(px(inset - 7. * open * unit)).top(px(inset - 34. * open * unit)))
    }

    fn background(&self, percent: f32, still: bool) -> Vec<Div> {
        let clock = if still { 0. } else { self.started.elapsed().as_secs_f32() };
        let drift = |period: f32| (1. - (2. * PI * clock / period).cos()) / 2.;
        let (a, b) = (drift(15.), drift(19.));
        let spot = |x: f32, y: f32| place(x, y, 1., 1.).rounded_full();
        let width = WIDTH * percent / 100.;
        let sheen = (clock % 3.2) / 3.2 * (WIDTH + 280.) - 280.;
        vec![
            spot(130. + 150. * a, 110. + 70. * a).shadow(glow(rgba(0x403cff8c).into(), 190., 150.)),
            spot(850. - 170. * b, 560. - 60. * b).shadow(glow(rgba(0x00aaff6b).into(), 200., 150.)),
            place(0., 0., width, HEIGHT)
                .overflow_hidden()
                .bg(stops(90., rgba(0x0054e626), rgb(0x0874ee)))
                .when(self.step == Step::Done, |d| d.opacity(0.75))
                .when(self.step == Step::Convert && !still, |d| {
                    d.child(place(sheen, 0., 140., HEIGHT).bg(stops(90., white(0.), white(0.14))))
                        .child(place(sheen + 140., 0., 140., HEIGHT).bg(stops(90., white(0.14), white(0.))))
                }),
        ]
    }

    fn title_bar(&self) -> impl IntoElement {
        let current = self.step as usize;
        let dots = (0..4).map(|i| {
            div().h(px(8.)).w(px(if i == current { 34. } else { 8. })).rounded(px(4.)).bg(white(if i <= current {
                1.
            } else {
                0.38
            }))
        });
        let name = title(19.).when(cfg!(target_os = "macos"), |d| d.ml(px(16.))).child("pst2mbox");
        div()
            .absolute()
            .left_0()
            .top_0()
            .w_full()
            .child(TitleBar::new().h(px(56.)).bg(transparent_black()).border_color(transparent_black()).child(name))
            .child(
                div()
                    .id("steps")
                    .role(Role::Status)
                    .aria_label(format!("Step {} of 4", current + 1))
                    .absolute()
                    .top(px(24.))
                    .left(px((WIDTH - 82.) / 2.))
                    .flex()
                    .gap(px(8.))
                    .children(dots),
            )
    }

    // ---------------------------------------------------------------- the four steps

    fn choose(&self, still: bool, cx: &mut Context<Self>) -> Div {
        let counting = self.file.is_some();
        let (head, text): (SharedString, SharedString) = match (&self.file, &self.error) {
            (Some(f), _) => ("Looking inside…".into(), f.name.clone().into()),
            (_, Some(e)) => ("That did not work".into(), sentence(e).into()),
            _ => ("Drop your Outlook file here".into(), "PST or OST, any size. The original is never changed.".into()),
        };
        self.rise(div(), 0., still)
            .absolute()
            .left(px(80.))
            .top(px(352.))
            .w(px(800.))
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .child(title(44.).child(head))
            .child(div().mt(px(12.)).mb(px(26.)).max_w(px(760.)).text_size(px(18.)).child(text))
            .when(!counting, |d| {
                d.child(pill("choose", "Choose a file", true, true).on_click(cx.listener(|m, _, _, cx| m.browse(cx))))
            })
    }

    fn account(&self, i: usize, c: &Choice, cx: &mut Context<Self>) -> Stateful<Div> {
        let hint = match (&c.account.kind, c.account.unsupported) {
            (_, Some(reason)) => reason.to_owned(),
            (Kind::Local, _) => "On this computer".into(),
            (Kind::Pop, _) => "POP, on this computer".into(),
            (Kind::Imap, _) => "IMAP, through Local Folders".into(),
        };
        let hint = c.profile_name.as_ref().map(|p| format!("{hint}, profile {p}")).unwrap_or(hint);
        let enabled = c.server.is_some();
        segment(("account", i), format!("{}, {hint}", c.account.name), i == self.choice, enabled)
            .flex_none()
            .w_full()
            .gap(px(12.))
            .justify_between()
            .when(!enabled, |d| d.opacity(0.55))
            .child(div().min_w_0().truncate().font_weight(FontWeight::BOLD).child(c.account.name.clone()))
            .child(div().flex_none().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(hint))
            .when(enabled, |d| d.on_click(cx.listener(move |m, _, _, cx| m.set(|m| m.choice = i, cx))))
    }

    fn setup(&self, still: bool, cx: &mut Context<Self>) -> Div {
        let Some(file) = &self.file else { return div() };
        let found = !self.choices.is_empty();
        let card = |id: &'static str, label: &'static str, hint: &'static str, on: bool, enabled: bool| {
            segment(id, format!("{label}. {hint}"), on, enabled)
                .flex_col()
                .items_start()
                .h(px(76.))
                .px(px(18.))
                .rounded(px(20.))
                .when(on, |d| d.shadow(drop_shadow(14., 32., 0.35)))
                .when(!on, |d| d.bg(rgba(DEEP)))
                .when(!enabled, |d| d.opacity(0.55))
                .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).child(label))
                .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(hint))
        };
        let hint = if found { "Found on this computer" } else { "Not found on this computer" };
        let targets = div()
            .flex()
            .gap(px(14.))
            .child(
                card("to-thunderbird", "Into Thunderbird", hint, !self.to_files, found)
                    .when(found, |d| d.on_click(cx.listener(|m, _, _, cx| m.set(|m| m.to_files = false, cx)))),
            )
            .child(
                card("to-files", "Just the files", "Save as mbox", self.to_files, true)
                    .on_click(cx.listener(|m, _, _, cx| m.set(|m| m.to_files = true, cx))),
            );
        let label = |text: &'static str| div().font_weight(FontWeight::SEMIBOLD).child(text);
        let mut accounts = || {
            let rows: Vec<_> = self.choices.iter().enumerate().map(|(i, c)| self.account(i, c, cx)).collect();
            let list = tray().id("accounts").flex_col().max_h(px(148.)).overflow_y_scroll().children(rows);
            div().flex().flex_col().gap(px(8.)).child(label("Which account?")).child(list)
        };
        let targets_detail = if self.to_files { self.file_options(cx) } else { accounts() };

        let notice = self.notice(cx);
        let ready = !matches!(notice, Some(Notice::Blocked(_)));
        let place = match self.chosen() {
            None => {
                let name = self.parent.file_name().map(|n| n.to_string_lossy().into_owned());
                format!("Saves to {}", name.unwrap_or_else(|| self.parent.display().to_string()))
            }
            Some(c) if c.account.kind == Kind::Imap => "Adds to Local Folders first".into(),
            Some(c) => format!("Adds to {}", c.account.name),
        };
        let detail = div().text_size(px(14.)).map(|d| match notice {
            Some(Notice::Blocked(s) | Notice::Hint(s)) => {
                d.font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xffd27a)).child(s)
            }
            None => d.child(self.period_text(cx)),
        });
        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .pt(px(18.))
            .border_t_1()
            .border_color(white(0.24))
            .child(
                div()
                    .id("summary")
                    .role(Role::Status)
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().min_w_0().truncate().child(place))
                            .when(self.to_files, |d| {
                                d.child(
                                    pressable("change", "Change where to save", true)
                                        .flex_none()
                                        .my(px(-2.))
                                        .rounded(px(6.))
                                        .underline()
                                        .child("Change")
                                        .on_click(cx.listener(|m, _, _, cx| m.browse_parent(cx))),
                                )
                            }),
                    )
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(10.))
                    .child(pill("back", "Back", false, true).on_click(cx.listener(|m, _, _, cx| m.restart(cx))))
                    .child(
                        pill("convert", "Convert", true, ready)
                            .when(ready, |d| d.on_click(cx.listener(|m, _, _, cx| m.start(cx)))),
                    ),
            );
        let periods = [(Period::All, "All of them"), (Period::LastYear, "Last year"), (Period::Custom, "Custom")];
        let picker = |state: &Entity<DatePickerState>, name: &'static str| {
            div()
                .w(px(154.))
                .rounded(px(12.))
                .bg(rgba(DEEP))
                .font_weight(FontWeight::SEMIBOLD)
                .child(DatePicker::new(state).large().accessibility_label(name))
        };
        let period = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().items_center().justify_between().child(label("Which emails?")).when(
                self.period == Period::Custom,
                |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(picker(&self.from, "From date"))
                            .child("to")
                            .child(picker(&self.to, "To date")),
                    )
                },
            ))
            .child(tray().children(periods.map(|(p, name)| {
                segment(name, name, self.period == p, true)
                    .child(name)
                    .on_click(cx.listener(move |m, _, _, cx| m.set(|m| m.period = p, cx)))
            })));
        let size = format!("{}, {} emails", size_text(file.bytes), number(file.messages.unwrap_or(0)));
        div()
            .absolute()
            .inset_0()
            .child(
                self.rise(div(), 0.05, still)
                    .absolute()
                    .left(px(50.))
                    .top(px(372.))
                    .w(px(290.))
                    .text_center()
                    .child(title(25.).truncate().child(file.name.clone()))
                    .child(div().mt(px(6.)).child(size)),
            )
            .child(
                self.rise(div(), 0.12, still)
                    .absolute()
                    .left(px(380.))
                    .top(px(74.))
                    .w(px(520.))
                    .flex()
                    .flex_col()
                    .gap(px(18.))
                    .child(title(34.).child("Where should it go?"))
                    .child(targets)
                    .child(targets_detail)
                    .child(period)
                    .child(footer),
            )
    }

    fn file_options(&self, cx: &mut Context<Self>) -> Div {
        let layouts = [(false, "One per folder"), (true, "One single file")].map(|(one, name)| {
            segment(name, name, self.one_file == one, true)
                .child(name)
                .on_click(cx.listener(move |m, _, _, cx| m.set(|m| m.one_file = one, cx)))
        });
        let text = "Also save attachments as separate files";
        let switch = Switch::new("attachments").checked(self.attachments).accessibility_label(text).large();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .font_weight(FontWeight::SEMIBOLD)
            .child("How many files?")
            .child(tray().children(layouts))
            .child(
                div()
                    .mt(px(6.))
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(text)
                    .child(switch.on_click(cx.listener(|m, on: &bool, _, cx| m.set(|m| m.attachments = *on, cx)))),
            )
    }

    fn letters(&self) -> Div {
        let clock = self.started.elapsed().as_secs_f32();
        place(262., 176., 420., 90.).children((0..9).map(|i| {
            let phase = (clock / 1.9 + i as f32 / 9.).fract();
            let (x, scale, alpha) = if phase < 0.12 {
                let k = phase / 0.12;
                (40. * k, mix(0.6, 1., k), k)
            } else {
                let k = (phase - 0.12) / 0.88;
                (mix(40., 352., k * k * (3. - 2. * k)), mix(1., 0.35, k), ((1. - phase) / 0.14).min(1.))
            };
            let y = 40. + (i * 5 % 9) as f32 * 3. - 54. * (PI * phase).sin();
            let (w, h) = (38. * scale, 27. * scale);
            let at = place(x + (38. - w) / 2., y + (27. - h) / 2., w, h);
            at.opacity(alpha).child(img("letter.svg").size_full())
        }))
    }

    fn convert(&self, percent: f32, importing: bool, still: bool, cx: &mut Context<Self>) -> Div {
        let (Some(job), Some(file)) = (&self.job, &self.file) else { return div() };
        let (done, total) = job.monitor.progress();
        let seconds = job.started.elapsed().as_secs_f64();
        let share = done as f64 / total.max(1) as f64;
        let account = match self.chosen() {
            Some(c) if c.account.kind != Kind::Imap => c.account.name.clone(),
            _ => "Local Folders".into(),
        };
        let text = if job.cancelling {
            "Cancelling and cleaning up…".into()
        } else if importing {
            format!("Importing into {account}")
        } else if job.finishing.is_some() {
            "Finishing the files…".into()
        } else if seconds < 1.5 || done == 0 {
            "Converting…".into()
        } else {
            let left = time_text(seconds * (1. - share) / share);
            let speed = file.bytes as f64 * share / seconds / 1_048_576.;
            format!("Converting, {left} left at {speed:.0} MB/s")
        };
        // Once everything is converted, only storing and checking it remains
        let stoppable = !job.cancelling && job.finishing.is_none();
        let count = match importing {
            true => format!("{} emails converted", number(job.monitor.converted())),
            false => format!("{} of {} emails", number(done), number(total)),
        };
        let since = job.finishing.filter(|_| importing).unwrap_or(self.step_since).elapsed().as_secs_f32();
        let k = if still { 1. } else { ease_out(since / 0.8) };
        let pst = place(160., 138. + 22. * (1. - k), 124., 156.)
            .opacity(k)
            .child(place(14., 16., 96., 130.).rounded(px(16.)).shadow(drop_shadow(18., 40., 0.5)))
            .child(img("pst.svg").absolute().size_full())
            .child(
                place(0., 92., 124., 64.)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0x2a1a00))
                    .child(title(25.).line_height(px(24.)).child(extension(&file.name)))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(17.))
                            .font_weight(FontWeight::BOLD)
                            .child(size_text(file.bytes)),
                    ),
            );
        let thunderbird = place(668., 136. + 22. * (1. - k), 160., 164.)
            .opacity(k)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .size(px(128.))
                    .flex_none()
                    .rounded(px(34.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(stops(180., rgb(0xffffff), rgb(0xdcecff)))
                    .shadow(drop_shadow(18., 40., 0.45))
                    .child(img("thunderbird.png").size(px(116.))),
            )
            .child(div().font_weight(FontWeight::BOLD).child("Thunderbird"));
        div()
            .absolute()
            .inset_0()
            .when(!still, |d| d.child(self.letters()))
            .child(if importing { thunderbird } else { pst })
            .child(
                self.rise(div(), 0., still)
                    .absolute()
                    .left(px(80.))
                    .top(px(334.))
                    .w(px(800.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        title(124.)
                            .id("progress")
                            .role(Role::ProgressIndicator)
                            .aria_label("Progress")
                            .aria_numeric_value(percent.floor() as f64)
                            .line_height(px(124.))
                            .child(format!("{:.0}%", percent.floor())),
                    )
                    .child(div().mt(px(14.)).text_size(px(19.)).font_weight(FontWeight::SEMIBOLD).child(count))
                    .child(div().mt(px(2.)).child(text))
                    .child(div().mt(px(20.)).child(pill("cancel", "Cancel", false, stoppable).when(stoppable, |d| {
                        d.on_click(cx.listener(|m, _, _, cx| {
                            m.cancel();
                            cx.notify();
                        }))
                    }))),
            )
    }

    fn done(&self, still: bool, cx: &mut Context<Self>) -> Div {
        let Some(report) = &self.report else { return div() };
        let s = &report.summary;
        let emails = if s.converted == 1 { "email" } else { "emails" };
        let head = format!(
            "{} {emails} {}",
            number(s.converted),
            match (self.to_files, s.converted) {
                (false, _) => "imported",
                (true, 1) => "is ready",
                (true, _) => "are ready",
            }
        );
        let time = time_text(s.seconds);
        let text = match (s.complete, s.warnings.is_empty()) {
            (true, false) => format!("Finished in {time}. Please read the notes below."),
            (true, true) => format!("Finished in {time}. Every email could be read."),
            (false, _) => format!("Finished in {time}, but parts of the file are damaged."),
        };
        let next = match (&self.error, self.chosen()) {
            (Some(e), _) => e.clone(),
            (_, None) => format!("Saved in {}", report.place),
            (_, Some(c)) if c.account.kind == Kind::Imap => format!(
                "They are in Local Folders, in the folder {}. To upload them to {}, drag folders there in Thunderbird.",
                report.place, c.account.name
            ),
            (_, Some(c)) => format!("You will find them in {}, in the folder {}.", c.account.name, report.place),
        };
        let clean = |w: &String| {
            let text = w.trim_start_matches("WARNING: ").trim_start_matches("ERROR: ");
            sentence(text)
        };
        let warnings: Vec<String> = s.warnings.iter().map(clean).collect();
        let report_text = warnings.join("\n");
        let rings = [(0.1, 1.5, 0xffffff), (0.3, 1.9, 0x9fdcff)].map(|(delay, length, color)| {
            let k = (self.t() - delay) / length;
            let size = 220. * mix(0.55, 2.1, ease_out(k));
            let visible = !still && (0. ..1.).contains(&k);
            place(480. - size / 2., 192. - size / 2., size, size)
                .rounded_full()
                .border_2()
                .border_color(rgb(color))
                .opacity(if visible { 0.9 * (1. - ease_out(k)) } else { 0. })
        });
        div().absolute().inset_0().children(rings).child(
            self.rise(div(), 0.15, still)
                .absolute()
                .left(px(80.))
                .top(px(if warnings.is_empty() { 340. } else { 306. }))
                .w(px(800.))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .child(title(44.).child(head))
                .child(div().mt(px(12.)).mb(px(24.)).text_size(px(18.)).child(text))
                .child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .child(
                            pill("show", if self.to_files { "Show in folder" } else { "Open Thunderbird" }, true, true)
                                .on_click(cx.listener(|m, _, _, cx| m.show_result(cx))),
                        )
                        .child(
                            pill("again", "Convert another", false, true)
                                .on_click(cx.listener(|m, _, _, cx| m.restart(cx))),
                        ),
                )
                .child(
                    div()
                        .id("next")
                        .role(Role::Status)
                        .mt(px(20.))
                        .max_w(px(700.))
                        .text_size(px(15.))
                        .line_clamp(3)
                        .child(next),
                )
                .when(!warnings.is_empty(), |d| {
                    d.child(
                        div()
                            .id("warnings")
                            .mt(px(14.))
                            .w(px(700.))
                            .max_h(px(92.))
                            .overflow_y_scroll()
                            .px(px(16.))
                            .py(px(10.))
                            .rounded(px(14.))
                            .bg(rgba(DEEP))
                            .text_size(px(14.))
                            .text_left()
                            .children(warnings.iter().map(|w| div().child(w.clone())))
                            .child(
                                pressable("copy", "Copy this list", true)
                                    .mt(px(4.))
                                    .rounded(px(6.))
                                    .underline()
                                    .child("Copy this list")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(report_text.clone()))
                                    }),
                            ),
                    )
                }),
        )
    }
}

fn extension(name: &str) -> SharedString {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_uppercase()).filter(|e| (1..=4).contains(&e.chars().count()));
    ext.unwrap_or_else(|| "PST".into()).into()
}

impl Render for Model {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let still = cx.reduce_motion();
        let (percent, importing) = self.tick(still);
        let over = self.step == Step::Choose && cx.has_active_drag();
        // An idle window in the background need not cost any energy
        if self.step == Step::Convert || (!still && (window.is_window_active() || self.t() < 3.)) {
            window.request_animation_frame();
        }
        let content = match self.step {
            Step::Choose => self.choose(still, cx),
            Step::Setup => self.setup(still, cx),
            Step::Convert => self.convert(percent, importing, still, cx),
            Step::Done => self.done(still, cx),
        };
        div()
            .id("window")
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(FONT)
            .text_size(px(16.))
            .line_height(relative(1.45))
            .text_color(white(1.))
            .bg(stops(118., rgb(0x0003a8), rgb(0x0055e0)))
            .on_drop(cx.listener(|m, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    m.open(path.clone(), cx);
                }
            }))
            .children(self.background(percent, still))
            .when(self.step == Step::Choose, |d| {
                d.child(
                    place(24., 64., 912., 552.)
                        .rounded(px(28.))
                        .border_2()
                        .border_dashed()
                        .border_color(white(if over { 1. } else { 0.42 }))
                        .when(over, |d| d.bg(rgba(0x78c8ff29))),
                )
            })
            .child(self.mark(importing, over, still))
            .child(content)
            .child(self.title_bar())
    }
}
