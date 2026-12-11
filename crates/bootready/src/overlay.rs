//! Lightweight logon toast: top-center, click-through, non-activating.
//! Plain Win32 + GDI; one thread; driven by WM_TIMER. All readiness logic
//! lives in `bootready_core::session::Session`.

use std::cell::RefCell;
use std::ptr::{null, null_mut};

use bootready_core::session::{self, Session};
use bootready_core::toast::ToastKind;
use bootready_core::util::{accent_rgb, dark_mode, wide};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TIMER_PAINT: usize = 1;
const TIMER_SAMPLE: usize = 2;
const TIMER_FADE: usize = 3;
const PAINT_MS: u32 = 500;
const FADE_MS: u32 = 30;
const ALPHA: u8 = 245;

// Base layout at 96 DPI.
const W: i32 = 380;
const H: i32 = 80;
const PAD: i32 = 16;
const TOP_MARGIN: i32 = 12;

struct Palette {
    bg: COLORREF,
    border: COLORREF,
    text: COLORREF,
    sub: COLORREF,
    track: COLORREF,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

// Windows 11 Mica base tints (what Mica resolves to on a small surface).
const DARK: Palette = Palette {
    bg: rgb(32, 32, 32),
    border: rgb(58, 58, 58),
    text: rgb(255, 255, 255),
    sub: rgb(200, 200, 200),
    track: rgb(70, 70, 70),
};
const LIGHT: Palette = Palette {
    bg: rgb(243, 243, 243),
    border: rgb(222, 222, 222),
    text: rgb(26, 26, 26),
    sub: rgb(96, 96, 96),
    track: rgb(214, 214, 214),
};

enum Phase {
    Running,
    Fading(u8),
}

struct App {
    session: Session,
    phase: Phase,
    bench: bool,
    painted: bool,
    palette: &'static Palette,
    accent: COLORREF,
    scale: f64,
    font_title: HFONT,
    font_detail: HFONT,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

enum Action {
    None,
    Repaint,
    Alpha(u8),
    StartFade,
    Close,
}

/// Windows' default UI font (system message font, DPI-scaled).
/// `weight` 0 keeps the default weight.
fn default_font(dpi: u32, weight: i32) -> HFONT {
    unsafe {
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let ok = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            &mut ncm as *mut _ as *mut _,
            0,
            dpi,
        );
        if ok == 0 {
            return GetStockObject(DEFAULT_GUI_FONT) as HFONT;
        }
        let mut lf = ncm.lfMessageFont;
        if weight != 0 {
            lf.lfWeight = weight;
        }
        CreateFontIndirectW(&lf)
    }
}

impl App {
    fn on_timer(&mut self, id: usize) -> Action {
        match id {
            TIMER_PAINT => {
                if self.session.finished() {
                    return if self.session.hold_elapsed() { Action::StartFade } else { Action::None };
                }
                self.session.tick();
                Action::Repaint
            }
            TIMER_SAMPLE => {
                self.session.sample();
                Action::Repaint
            }
            TIMER_FADE => match self.phase {
                Phase::Fading(a) if a <= 20 => Action::Close,
                Phase::Fading(a) => {
                    self.phase = Phase::Fading(a - 20);
                    Action::Alpha(a - 20)
                }
                Phase::Running => Action::None,
            },
            _ => Action::None,
        }
    }

    fn s(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }

    unsafe fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);

            // Double buffer to avoid flicker.
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem, bmp as HGDIOBJ);
            let p = self.palette;

            // Background + 1 px border.
            let border = CreateSolidBrush(p.border);
            FillRect(mem, &rc, border);
            DeleteObject(border as HGDIOBJ);
            let inner = RECT { left: 1, top: 1, right: w - 1, bottom: h - 1 };
            let bg = CreateSolidBrush(p.bg);
            FillRect(mem, &inner, bg);
            DeleteObject(bg as HGDIOBJ);

            SetBkMode(mem, TRANSPARENT as _);
            let pad = self.s(PAD);
            let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER;

            let old_font = SelectObject(mem, self.font_title as HGDIOBJ);
            SetTextColor(mem, p.text);
            let mut r = RECT { left: pad, top: self.s(12), right: w - pad, bottom: self.s(34) };
            let t = wide(&self.session.title);
            DrawTextW(mem, t.as_ptr(), -1, &mut r, flags);

            SelectObject(mem, self.font_detail as HGDIOBJ);
            SetTextColor(mem, p.sub);
            let mut r = RECT { left: pad, top: self.s(36), right: w - pad, bottom: self.s(54) };
            let d = wide(&self.session.detail);
            DrawTextW(mem, d.as_ptr(), -1, &mut r, flags);
            SelectObject(mem, old_font);

            // Progress bar: rounded track + accent fill.
            let (bx, by, bw, bh) = (pad, self.s(62), w - 2 * pad, self.s(4).max(3));
            let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));
            let track = CreateSolidBrush(p.track);
            let old_brush = SelectObject(mem, track as HGDIOBJ);
            RoundRect(mem, bx, by, bx + bw + 1, by + bh + 1, bh, bh);
            let fw = ((bw as f64) * self.session.progress.clamp(0.0, 1.0)).round() as i32;
            if fw > 0 {
                let fill = CreateSolidBrush(self.accent);
                SelectObject(mem, fill as HGDIOBJ);
                RoundRect(mem, bx, by, bx + fw.max(bh) + 1, by + bh + 1, bh, bh);
                SelectObject(mem, track as HGDIOBJ);
                DeleteObject(fill as HGDIOBJ);
            }
            SelectObject(mem, old_brush);
            SelectObject(mem, old_pen);
            DeleteObject(track as HGDIOBJ);

            BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            DeleteObject(bmp as HGDIOBJ);
            DeleteDC(mem);
            EndPaint(hwnd, &ps);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                // Never call back into Win32 while APP is borrowed (re-entrancy).
                let action =
                    APP.with(|a| a.borrow_mut().as_mut().map_or(Action::None, |app| app.on_timer(wp)));
                match action {
                    Action::Repaint => {
                        InvalidateRect(hwnd, null(), 0);
                    }
                    Action::Alpha(a) => {
                        SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                    }
                    Action::StartFade => {
                        APP.with(|a| {
                            if let Some(app) = a.borrow_mut().as_mut() {
                                app.phase = Phase::Fading(ALPHA);
                            }
                        });
                        KillTimer(hwnd, TIMER_PAINT);
                        KillTimer(hwnd, TIMER_SAMPLE);
                        SetTimer(hwnd, TIMER_FADE, FADE_MS, None);
                    }
                    Action::Close => {
                        DestroyWindow(hwnd);
                    }
                    Action::None => {}
                }
                0
            }
            WM_PAINT => {
                let first = APP.with(|a| {
                    let mut b = a.borrow_mut();
                    let Some(app) = b.as_mut() else { return false };
                    app.paint(hwnd);
                    let first = !app.painted;
                    if first {
                        app.painted = true;
                        app.session.mark_first_paint();
                    }
                    first && app.bench
                });
                if first {
                    // --bench: one frame is all we need.
                    session::write_bench(ToastKind::Lite);
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Show the toast and run until readiness (or timeout) + fade-out.
/// `bench`: render one frame off-screen, record cost, exit.
pub fn run(cfg: session::Config, bench: bool) {
    let session = Session::new(cfg);
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class = wide("BootReadyOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let dpi = GetDpiForSystem().max(96);
        let scale = dpi as f64 / 96.0;
        let (w, h) = ((W as f64 * scale) as i32, (H as f64 * scale) as i32);
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut _ as *mut _, 0);
        let (x, y) = if bench {
            (-32000, -32000) // off-screen
        } else {
            (
                work.left + ((work.right - work.left) - w) / 2,
                work.top + (TOP_MARGIN as f64 * scale) as i32,
            )
        };

        let title = wide("bootready");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            bootready_core::log::log("overlay failed to start");
            return;
        }
        SetLayeredWindowAttributes(hwnd, 0, ALPHA, LWA_ALPHA);
        let dark = dark_mode();
        let round: i32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const i32 as *const _, 4);
        let dark_flag: i32 = dark as i32;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark_flag as *const i32 as *const _, 4);

        let accent = accent_rgb().map_or(if dark { rgb(76, 194, 255) } else { rgb(0, 103, 192) }, |(r, g, b)| rgb(r, g, b));
        let app = App {
            session,
            phase: Phase::Running,
            bench,
            painted: false,
            palette: if dark { &DARK } else { &LIGHT },
            accent,
            scale,
            font_title: default_font(dpi, FW_SEMIBOLD as i32),
            font_detail: default_font(dpi, 0),
        };
        let (ft, fd) = (app.font_title, app.font_detail);
        APP.with(|a| *a.borrow_mut() = Some(app));

        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        UpdateWindow(hwnd);
        if !bench {
            SetTimer(hwnd, TIMER_PAINT, PAINT_MS, None);
            SetTimer(hwnd, TIMER_SAMPLE, session::SAMPLE_MS as u32, None);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        DeleteObject(ft as HGDIOBJ);
        DeleteObject(fd as HGDIOBJ);
        if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
            if !app.bench {
                app.session.complete();
            }
        }
    }
}
