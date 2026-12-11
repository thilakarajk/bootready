//! "Speed up startup" window: recommended startup apps / services with
//! toggles, Apply, and the logon-toast choice with measured load cost.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use bootready_core::apply;
use bootready_core::estimate::State;
use bootready_core::recommend::{self, Impact, Rec};
use bootready_core::toast::{self, Comparison, Cost, Source, ToastKind};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::look;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct RecommendView {
    recs: Vec<Rec>,
    checked: Vec<bool>,
    state: State,
    comparison: Comparison,
    toast: ToastKind,
    busy: bool,
    status: Option<SharedString>,
}

/// The small elevated helper (bootready.exe) next to this exe.
fn helper_exe() -> PathBuf {
    std::env::current_exe()
        .map(|p| p.with_file_name("bootready.exe"))
        .unwrap_or_else(|_| bootready_core::util::data_dir().join("bootready.exe"))
}

fn cost_line(c: Option<(Cost, Source)>) -> String {
    match c {
        Some((c, src)) => format!(
            "First paint {:.0} ms · CPU {:.2} s · {:.1} MB read · {:.0} MB RAM — {}",
            c.paint_ms,
            c.cpu_s,
            c.read_mb,
            c.mem_mb,
            match src {
                Source::Install => "measured at install",
                Source::Logon => "measured at logon",
            }
        ),
        None => "Not measured yet".into(),
    }
}

impl RecommendView {
    pub fn new() -> Self {
        let recs = recommend::analyse();
        let checked = recs.iter().map(|r| r.preselected).collect();
        let state = State::load_or_profile();
        let comparison = toast::compare(&state);
        let toast = ToastKind::current(&state);
        RecommendView { recs, checked, state, comparison, toast, busy: false, status: None }
    }

    fn reload(&mut self) {
        let keep = self.status.take();
        *self = RecommendView::new();
        self.status = keep;
    }

    fn selected(&self) -> Vec<bootready_core::recommend::Target> {
        self.recs.iter().zip(&self.checked).filter(|(_, c)| **c).map(|(r, _)| r.target.clone()).collect()
    }

    fn apply_selected(&mut self, cx: &mut Context<Self>) {
        let targets = self.selected();
        if targets.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        self.status = Some("Applying…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let rep = cx
                .background_executor()
                .spawn(async move { apply::apply(&targets, &helper_exe()) })
                .await;
            let _ = this.update(cx, |v, cx| {
                let mut msg = format!("Applied {} change(s)", rep.done.len());
                if !rep.skipped.is_empty() {
                    msg += &format!(" · {} skipped (administrator permission declined)", rep.skipped.len());
                }
                if !rep.failed.is_empty() {
                    msg += &format!(" · {} failed: {}", rep.failed.len(), rep.failed[0].1);
                }
                msg += " · Undo any time: bootready --restore";
                v.busy = false;
                v.status = Some(msg.into());
                v.reload();
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_toast(&mut self, kind: ToastKind, cx: &mut Context<Self>) {
        if kind == self.toast || self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    Command::new(helper_exe())
                        .args(["--toast", kind.key()])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status = Some(if ok {
                    format!("Logon toast set to {}", kind.label()).into()
                } else {
                    "Could not change the logon task".into()
                });
                v.reload();
                cx.notify();
            });
        })
        .detach();
    }

    fn impact_tag(impact: Impact) -> Tag {
        let tag = match impact {
            Impact::High => Tag::danger(),
            Impact::Medium => Tag::warning(),
            Impact::Low => Tag::success(),
            Impact::Unknown => Tag::secondary(),
        };
        tag.small().rounded_full().child(impact.label())
    }

    fn row(&self, i: usize, rec: &Rec, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let icon = if rec.target.is_service() { IconName::Settings } else { IconName::Play };
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .when(i > 0, |d| d.border_t_1().border_color(theme.border))
            .child(
                Switch::new(("rec", i))
                    .checked(self.checked[i])
                    .on_click(cx.listener(move |v, on: &bool, _, cx| {
                        v.checked[i] = *on;
                        cx.notify();
                    })),
            )
            .child(Icon::new(icon).size_4().text_color(theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(rec.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(format!("{} · {}", rec.reason, rec.detail)),
                    ),
            )
            .when(rec.impact != Impact::Unknown, |d| d.child(Self::impact_tag(rec.impact)))
            .child(
                div()
                    .w(px(110.))
                    .flex()
                    .justify_end()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if rec.target.needs_admin() {
                        format!("{} · admin", rec.target.change_label())
                    } else {
                        rec.target.change_label().to_string()
                    }),
            )
    }

    fn toast_option(&self, kind: ToastKind, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let selected = self.toast == kind;
        let cost = match kind {
            ToastKind::Lite => self.comparison.lite,
            ToastKind::Gpui => self.comparison.gpui,
        };
        let note = match kind {
            ToastKind::Lite => "Recommended for fastest boot",
            ToastKind::Gpui => "Mica look · GPU rendered",
        };
        div()
            .id(kind.key())
            .flex_1()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(if selected { theme.primary } else { theme.border })
            .when(selected, |d| d.bg(theme.primary.opacity(0.08)))
            .cursor_pointer()
            .on_click(cx.listener(move |v, _, _, cx| v.choose_toast(kind, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(kind.label()))
                    .when(selected, |d| d.child(Icon::new(IconName::Check).size_4().text_color(theme.primary))),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(note))
            .child(div().text_xs().child(cost_line(cost)))
    }
}

impl Render for RecommendView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let n_selected = self.checked.iter().filter(|c| **c).count();
        let subtitle = format!(
            "Estimated startup {:.0} s · {} item{} can be changed",
            self.state.estimate_secs,
            self.recs.len(),
            if self.recs.len() == 1 { "" } else { "s" }
        );
        let rows: Vec<AnyElement> =
            self.recs.clone().iter().enumerate().map(|(i, r)| self.row(i, r, cx).into_any_element()).collect();
        let lite = self.toast_option(ToastKind::Lite, cx).into_any_element();
        let gpui_opt = self.toast_option(ToastKind::Gpui, cx).into_any_element();

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .text_color(theme.foreground)
            // Header
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(Icon::new(IconName::Cpu).size_6().text_color(theme.primary))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Speed up startup"))
                            .child(div().text_sm().text_color(theme.muted_foreground).child(subtitle)),
                    ),
            )
            // Recommendations
            .child(
                div()
                    .id("recs")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(look::card(cx))
                    .when(rows.is_empty(), |d| {
                        d.flex().items_center().justify_center().p_6().child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Startup is already lean — nothing to change."),
                        )
                    })
                    .children(rows),
            )
            // Logon toast choice
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Logon toast"))
                    .child(div().flex().gap_3().child(lite).child(gpui_opt))
                    .when_some(
                        self.comparison.delta_secs.filter(|_| self.comparison.considerable),
                        |d, delta| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(theme.warning.opacity(0.12))
                                    .border_1()
                                    .border_color(theme.warning.opacity(0.5))
                                    .child(Icon::new(IconName::TriangleAlert).size_4().text_color(theme.warning))
                                    .child(div().text_xs().child(format!(
                                        "Rich toast adds ~{delta:.1} s to every boot (≈{:.1} % of your {:.0} s startup).",
                                        self.comparison.delta_pct.unwrap_or(0.0),
                                        self.state.estimate_secs
                                    ))),
                            )
                        },
                    ),
            )
            // Footer
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .children(self.status.clone()),
                    )
                    .child(Button::new("close").label("Close").on_click(|_, _, cx| cx.quit()))
                    .child(
                        Button::new("apply")
                            .primary()
                            .label(format!("Apply {n_selected} selected"))
                            .loading(self.busy)
                            .disabled(n_selected == 0 || self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.apply_selected(cx))),
                    ),
            )
    }
}

pub fn run() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        look::apply(cx);
        let bounds = Bounds::centered(None, size(px(720.), px(620.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("bootready — speed up startup".into()),
                ..Default::default()
            }),
            window_background: WindowBackgroundAppearance::MicaBackdrop,
            window_min_size: Some(size(px(600.), px(480.))),
            app_id: Some("bootready".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| RecommendView::new())).detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}
