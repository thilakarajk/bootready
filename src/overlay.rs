//! Top-center, click-through, non-activating progress "toast".
//! Plain Win32 + GDI; one thread; everything driven by WM_TIMER.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::checker::Checker;
use crate::util::wide;

const TIMER_PAINT: usize = 1;
const TIMER_SAMPLE: usize = 2;
const TIMER_FADE: usize = 3;
const PAINT_MS: u32 = 500;
const SAMPLE_MS: u32 = 2000;
const FADE_MS: u32 = 30;
const ALPHA: u8 = 240;
const HOLD_READY_SECS: f64 = 3.0;
const HOLD_TIMEOUT_SECS: f64 = 6.0;
/// Progress never shows more than this until readiness is confirmed.
const MAX_PENDING_PROGRESS: f64 = 0.95;

// Base layout at 96 DPI.
const W: i32 = 380;
const H: i32 = 80;
const PAD: i32 = 16;
const TOP_MARGIN: i32 = 12;

pub struct Config {
    pub estimate_secs: f64,
    /// Seconds since logon at the moment this process started.
    pub base_elapsed: f64,
    pub timeout_secs: f64,
    pub verbose: bool,
}

/// Outcome reported back to main once the window is gone.
pub struct Outcome {
    pub ready: bool,
    /// Seconds since logon when readiness was confirmed (or timeout hit).
    pub elapsed: f64,
    pub pending: Vec<String>,
}

enum Phase {
    Running,
    Holding { until: f64 },
    Fading { alpha: u8 },
}

struct Palette {
    bg: COLORREF,
    text: COLORREF,
    sub: COLORREF,
    track: COLORREF,
    fill: COLORREF,
    done: COLORREF,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

const DARK: Palette = Palette {
    bg: rgb(32, 32, 32),
    text: rgb(255, 255, 255),
    sub: rgb(176, 176, 176),
    track: rgb(64, 64, 64),
    fill: rgb(76, 194, 255),
    done: rgb(108, 203, 95),
};
const LIGHT: Palette = Palette {
    bg: rgb(249, 249, 249),
    text: rgb(26, 26, 26),
    sub: rgb(96, 96, 96),
    track: rgb(224, 224, 224),
    fill: rgb(0, 103, 192),
    done: rgb(15, 123, 15),
};

struct App {
    cfg: Config,
    checker: Checker,
    start: Instant,
    phase: Phase,
    title: String,
    detail: String,
    progress: f64,
    finished: bool,
    outcome: Option<Outcome>,
    palette: &'static Palette,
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

fn dark_mode() -> bool {
    crate::util::reg_dword(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    ) == Some(0)
}

/// Windows' default UI font (the system "message font": face and size as the
/// user has configured, scaled for `dpi`). `weight` of 0 keeps the default weight.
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
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn since_logon(&self) -> f64 {
        self.cfg.base_elapsed + self.now()
    }

    /// Update progress text from elapsed time vs estimate (no sampling).
    fn tick_progress(&mut self) {
        if self.finished {
            return;
        }
        let elapsed = self.since_logon();
        let est = self.cfg.estimate_secs.max(1.0);
        self.progress = (elapsed / est).min(MAX_PENDING_PROGRESS);
        let left = (est - elapsed).ceil();
        self.title = if left >= 1.0 {
            format!("Getting your PC ready… about {left:.0} s left")
        } else {
            "Almost ready…".to_string()
        };
    }

    fn on_sample(&mut self) {
        if self.finished {
            return;
        }
        let now = self.now();
        let s = self.checker.sample(now);
        if self.cfg.verbose {
            crate::log::log(&format!(
                "sample t={:.0}s cpu={:.0}% disk_idle={} svc={:?} apps={:?} ready={}",
                self.since_logon(),
                s.cpu_busy,
                s.disk_idle.map_or("n/a".into(), |d| format!("{d:.0}%")),
                s.pending_services,
                s.pending_apps,
                s.ready
            ));
        }
        if s.ready {
            let elapsed = self.since_logon();
            self.finish(true, elapsed, Vec::new());
            self.title = "Ready to work ✓".to_string();
            self.detail = format!("Startup settled in {elapsed:.0} s");
        } else if now >= self.cfg.timeout_secs {
            let mut pending = s.pending_services.clone();
            pending.extend(s.pending_apps.iter().cloned());
            let elapsed = self.since_logon();
            self.title = "Startup still busy — you can start working".to_string();
            self.detail = if s.detail.is_empty() { "Timed out".into() } else { s.detail };
            self.finish(false, elapsed, pending);
        } else {
            self.detail = s.detail;
        }
    }

    fn finish(&mut self, ready: bool, elapsed: f64, pending: Vec<String>) {
        self.finished = true;
        self.progress = 1.0;
        let hold = if ready { HOLD_READY_SECS } else { HOLD_TIMEOUT_SECS };
        self.phase = Phase::Holding { until: self.now() + hold };
        self.outcome = Some(Outcome { ready, elapsed, pending });
    }

    fn on_timer(&mut self, id: usize) -> Action {
        match id {
            TIMER_PAINT => {
                if let Phase::Holding { until } = self.phase {
                    if self.now() >= until {
                        self.phase = Phase::Fading { alpha: ALPHA };
                        return Action::StartFade;
                    }
                    return Action::None;
                }
                self.tick_progress();
                Action::Repaint
            }
            TIMER_SAMPLE => {
                self.on_sample();
                Action::Repaint
            }
            TIMER_FADE => match self.phase {
                Phase::Fading { alpha } if alpha <= 20 => Action::Close,
                Phase::Fading { alpha } => {
                    let a = alpha - 20;
                    self.phase = Phase::Fading { alpha: a };
                    Action::Alpha(a)
                }
                _ => Action::None,
            },
            _ => Action::None,
        }
    }

    fn s(&self, v: i32) -> i32 {
        (v as f64 * self.scale).round() as i32
    }

    unsafe fn paint(&self, hwnd: HWND) {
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

        let bg = CreateSolidBrush(p.bg);
        FillRect(mem, &rc, bg);
        DeleteObject(bg as HGDIOBJ);

        SetBkMode(mem, TRANSPARENT as _);
        let pad = self.s(PAD);

        let old_font = SelectObject(mem, self.font_title as HGDIOBJ);
        SetTextColor(mem, p.text);
        let mut r = RECT { left: pad, top: self.s(12), right: w - pad, bottom: self.s(34) };
        let t = wide(&self.title);
        DrawTextW(mem, t.as_ptr(), -1, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER);

        SelectObject(mem, self.font_detail as HGDIOBJ);
        SetTextColor(mem, p.sub);
        let mut r = RECT { left: pad, top: self.s(36), right: w - pad, bottom: self.s(54) };
        let d = wide(&self.detail);
        DrawTextW(mem, d.as_ptr(), -1, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER);
        SelectObject(mem, old_font);

        // Progress bar: rounded track + fill.
        let (bx, by, bw, bh) = (pad, self.s(62), w - 2 * pad, self.s(6).max(4));
        let null_pen = GetStockObject(NULL_PEN);
        let old_pen = SelectObject(mem, null_pen);
        let track = CreateSolidBrush(p.track);
        let old_brush = SelectObject(mem, track as HGDIOBJ);
        RoundRect(mem, bx, by, bx + bw + 1, by + bh + 1, bh, bh);
        let fw = ((bw as f64) * self.progress.clamp(0.0, 1.0)).round() as i32;
        if fw > 0 {
            let color = if self.finished && self.outcome.as_ref().is_some_and(|o| o.ready) {
                p.done
            } else {
                p.fill
            };
            let fill = CreateSolidBrush(color);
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            // Never call back into Win32 while APP is borrowed (re-entrancy).
            let action = APP.with(|a| {
                a.borrow_mut().as_mut().map_or(Action::None, |app| app.on_timer(wp))
            });
            match action {
                Action::Repaint => {
                    InvalidateRect(hwnd, null(), 0);
                }
                Action::Alpha(a) => {
                    SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                }
                Action::StartFade => {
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
            APP.with(|a| {
                if let Some(app) = a.borrow().as_ref() {
                    app.paint(hwnd);
                }
            });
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

/// Show the overlay and run until readiness (or timeout) + fade-out.
pub fn run(cfg: Config) -> Option<Outcome> {
    let checker = Checker::new();
    if cfg.verbose {
        crate::log::log(&format!("start: {}", checker.describe()));
    }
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
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.top + (TOP_MARGIN as f64 * scale) as i32;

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
            return None;
        }
        SetLayeredWindowAttributes(hwnd, 0, ALPHA, LWA_ALPHA);
        let round: i32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &round as *const i32 as *const _,
            4,
        );

        let mut app = App {
            cfg,
            checker,
            start: Instant::now(),
            phase: Phase::Running,
            title: String::new(),
            detail: "Checking startup apps and services…".to_string(),
            progress: 0.0,
            finished: false,
            outcome: None,
            palette: if dark_mode() { &DARK } else { &LIGHT },
            scale,
            font_title: default_font(dpi, FW_SEMIBOLD as i32),
            font_detail: default_font(dpi, 0),
        };
        app.tick_progress();
        let (ft, fd) = (app.font_title, app.font_detail);
        APP.with(|a| *a.borrow_mut() = Some(app));

        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_PAINT, PAINT_MS, None);
        SetTimer(hwnd, TIMER_SAMPLE, SAMPLE_MS, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        DeleteObject(ft as HGDIOBJ);
        DeleteObject(fd as HGDIOBJ);
        APP.with(|a| a.borrow_mut().take()).and_then(|app| app.outcome)
    }
}
