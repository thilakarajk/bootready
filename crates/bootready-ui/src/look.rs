//! Look: system light/dark, system accent colour, Mica.

use bootready_core::util::{accent_rgb, dark_mode};
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::HWND;

pub fn accent() -> Hsla {
    let (r, g, b) = accent_rgb().unwrap_or(if dark_mode() { (76, 194, 255) } else { (0, 103, 192) });
    rgb(((r as u32) << 16) | ((g as u32) << 8) | b as u32).into()
}

/// Follow the system theme and use the system accent for primary actions.
/// The window background is left transparent so Mica shows through.
pub fn apply(cx: &mut App) {
    Theme::change(if dark_mode() { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let a = accent();
    let t = Theme::global_mut(cx);
    t.primary = a;
    t.primary_hover = a.opacity(0.9);
    t.primary_active = a.opacity(0.8);
    t.button_primary = a;
    t.button_primary_hover = a.opacity(0.9);
    t.button_primary_active = a.opacity(0.8);
    t.ring = a;
    t.progress_bar = a;
    t.background = hsla(0., 0., 0., 0.);
    // Components read the semantic tokens; keep them in sync.
    t.tokens.primary = a.into();
    t.tokens.primary_hover = a.opacity(0.9).into();
    t.tokens.primary_active = a.opacity(0.8).into();
    t.tokens.button_primary = a.into();
    t.tokens.button_primary_hover = a.opacity(0.9).into();
    t.tokens.button_primary_active = a.opacity(0.8).into();
    t.tokens.button_primary_foreground = white().into();
    t.button_primary_foreground = white();
    t.primary_foreground = white();
    t.tokens.primary_foreground = white().into();
}

/// Card surface on top of Mica: translucent so the material stays visible.
pub fn card(cx: &App) -> Hsla {
    if cx.theme().is_dark() { hsla(0., 0., 1., 0.045) } else { hsla(0., 0., 1., 0.65) }
}

pub fn hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
        _ => None,
    }
}
