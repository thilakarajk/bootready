//! Rich logon toast (GPUI): same behaviour as the lightweight toast — the
//! readiness logic is the shared `Session` — drawn with GPUI (Mica, accent colour).

use std::time::Duration;

use bootready_core::session::{self, Config, Session};
use bootready_core::toast::ToastKind;
use gpui_kit::component::ActiveTheme;
use gpui_kit::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::look;

const W: f32 = 380.;
const H: f32 = 80.;
const TICK_MS: u64 = 500;
const FADE_MS: u64 = 30;

pub struct ToastView {
    session: Option<Session>,
    bench: bool,
    painted: bool,
    alpha: f32,
    title: SharedString,
    detail: SharedString,
    progress: f32,
    ready: bool,
}

impl ToastView {
    fn new(session: Session, bench: bool, cx: &mut Context<Self>) -> Self {
        let mut v = ToastView {
            session: Some(session),
            bench,
            painted: false,
            alpha: 1.0,
            title: SharedString::default(),
            detail: SharedString::default(),
            progress: 0.0,
            ready: false,
        };
        v.sync();
        if !bench {
            v.start_timers(cx);
        }
        v
    }

    fn sync(&mut self) {
        if let Some(s) = &self.session {
            self.title = s.title.clone().into();
            self.detail = s.detail.clone().into();
            self.progress = s.progress as f32;
            self.ready = s.ready();
        }
    }

    fn start_timers(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let samples_every = (session::SAMPLE_MS / TICK_MS).max(1);
            let mut n = 0u64;
            loop {
                cx.background_executor().timer(Duration::from_millis(TICK_MS)).await;
                n += 1;
                let fade = this
                    .update(cx, |v, cx| {
                        let Some(s) = v.session.as_mut() else { return true };
                        if s.finished() {
                            return s.hold_elapsed();
                        }
                        s.tick();
                        if n % samples_every == 0 {
                            s.sample();
                        }
                        v.sync();
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if fade {
                    break;
                }
            }
            // Fade out, then persist the result and exit.
            loop {
                cx.background_executor().timer(Duration::from_millis(FADE_MS)).await;
                let done = this
                    .update(cx, |v, cx| {
                        v.alpha = (v.alpha - 0.08).max(0.0);
                        cx.notify();
                        v.alpha <= 0.0
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
            let _ = this.update(cx, |v, cx| {
                if let Some(s) = v.session.take() {
                    s.complete();
                }
                cx.quit();
            });
        })
        .detach();
    }

    fn first_frame(&mut self, cx: &mut Context<Self>) {
        if self.painted {
            return;
        }
        self.painted = true;
        if let Some(s) = self.session.as_mut() {
            s.mark_first_paint();
        }
        if self.bench {
            session::write_bench(ToastKind::Gpui);
            cx.quit();
        }
    }
}

impl Render for ToastView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.painted {
            let this = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = this.update(cx, |v, cx| v.first_frame(cx));
            });
        }
        let theme = cx.theme();
        let accent = if self.ready { theme.success } else { theme.primary };
        let track = theme.muted;
        div()
            .size_full()
            .opacity(self.alpha)
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(look::card(cx))
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .truncate()
                    .child(self.title.clone()),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).truncate().child(self.detail.clone()))
            .child(
                div()
                    .mt_2()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(track)
                    .child(div().h_full().rounded_full().bg(accent).w(relative(self.progress.clamp(0.0, 1.0)))),
            )
    }
}

/// Make the toast click-through, non-activating, topmost and hidden from Alt-Tab.
fn make_toast_window(window: &Window) {
    let Some(hwnd) = look::hwnd(window) else { return };
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let ex = ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
        SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn run(cfg: Config, bench: bool) {
    let session = Session::new(cfg);
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        look::apply(cx);
        let size = size(px(W), px(H));
        let origin = if bench {
            point(px(-32000.), px(-32000.))
        } else {
            let d = cx.primary_display().map(|d| d.bounds());
            match d {
                Some(b) => point(b.origin.x + (b.size.width - size.width) / 2., b.origin.y + px(12.)),
                None => point(px(0.), px(12.)),
            }
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::MicaBackdrop,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            make_toast_window(window);
            cx.new(|cx| ToastView::new(session, bench, cx))
        })
        .detach_and_log_err(cx);
    });
}
