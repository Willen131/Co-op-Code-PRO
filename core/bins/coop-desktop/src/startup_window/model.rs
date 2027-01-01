//! Platform-independent stage whitelist, theme palette, locale, settings, and DPI layout math.

#[cfg(any(windows, test))]
use std::fs;
#[cfg(any(windows, test))]
use std::io::Read as _;
#[cfg(any(windows, test))]
use std::path::Path;

#[cfg(any(windows, test))]
use serde_json::Value;

#[cfg(any(windows, test))]
pub(super) const IDM_QUIT: usize = 1002;

#[cfg(any(windows, test))]
pub(super) const DEFAULT_DPI: u32 = 96;
#[cfg(any(windows, test))]
pub(super) const MIN_DPI: u32 = 96;
#[cfg(any(windows, test))]
pub(super) const MAX_DPI: u32 = 384;
#[cfg(any(windows, test))]
pub(super) const CLIENT_WIDTH_DIP: i32 = 420;
#[cfg(any(windows, test))]
pub(super) const CLIENT_HEIGHT_DIP: i32 = 224;

#[cfg(any(windows, test))]
const MAX_SETTINGS_BYTES: u64 = 256 * 1024;

#[cfg(any(windows, test))]
pub(super) use super::labels::{Locale, hint_text, quit_button_text, resolve_locale};
pub(super) use super::stages::Stage;

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThemeMode {
    Light,
    Dark,
    System,
}

#[cfg(any(windows, test))]
impl ThemeMode {
    pub(super) fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("dark") => Self::Dark,
            Some(v) if v.eq_ignore_ascii_case("light") => Self::Light,
            _ => Self::System,
        }
    }

    pub(super) const fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::System => system_dark,
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThemePalette {
    pub(super) bg: u32,
    pub(super) surface: u32,
    pub(super) surface_pressed: u32,
    pub(super) border: u32,
    pub(super) text_primary: u32,
    pub(super) text_secondary: u32,
    pub(super) track: u32,
    pub(super) accent: u32,
    pub(super) heavy_accent: u32,
    pub(super) badge_fg: u32,
}

#[cfg(any(windows, test))]
pub(super) const fn rgb_to_colorref(r: u8, g: u8, b: u8) -> u32 {
    ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
}

#[cfg(any(windows, test))]
impl ThemePalette {
    pub(super) const fn for_dark(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb_to_colorref(0x12, 0x12, 0x13),
                surface: rgb_to_colorref(0x1C, 0x1C, 0x1F),
                surface_pressed: rgb_to_colorref(0x27, 0x27, 0x2B),
                border: rgb_to_colorref(0x2E, 0x2E, 0x33),
                text_primary: rgb_to_colorref(0xF1, 0xF1, 0xF3),
                text_secondary: rgb_to_colorref(0xA1, 0xA1, 0xAA),
                track: rgb_to_colorref(0x27, 0x27, 0x2B),
                accent: rgb_to_colorref(0x22, 0xC5, 0x5E),
                heavy_accent: rgb_to_colorref(0xF5, 0x9E, 0x0B),
                badge_fg: rgb_to_colorref(0x0B, 0x0F, 0x0C),
            }
        } else {
            Self {
                bg: rgb_to_colorref(0xF4, 0xF4, 0xF4),
                surface: rgb_to_colorref(0xFF, 0xFF, 0xFF),
                surface_pressed: rgb_to_colorref(0xE4, 0xE4, 0xE7),
                border: rgb_to_colorref(0xD4, 0xD4, 0xD8),
                text_primary: rgb_to_colorref(0x18, 0x18, 0x1B),
                text_secondary: rgb_to_colorref(0x52, 0x52, 0x5B),
                track: rgb_to_colorref(0xE4, 0xE4, 0xE7),
                accent: rgb_to_colorref(0x16, 0xA3, 0x4A),
                heavy_accent: rgb_to_colorref(0xD9, 0x77, 0x06),
                badge_fg: rgb_to_colorref(0xFF, 0xFF, 0xFF),
            }
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StartupSettings {
    pub(super) theme_mode: ThemeMode,
    pub(super) language: Option<String>,
}

#[cfg(any(windows, test))]
impl StartupSettings {
    pub(super) fn load(home: &Path) -> Self {
        let path = home.join("userdata").join("client-settings.json");
        let root = read_bounded_settings(&path);
        let mode_raw = root
            .get("appearanceMode")
            .and_then(Value::as_str)
            .or_else(|| root.get("theme").and_then(Value::as_str));
        let language = root
            .get("language")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        Self {
            theme_mode: ThemeMode::parse(mode_raw),
            language,
        }
    }
}

#[cfg(any(windows, test))]
fn read_bounded_settings(path: &Path) -> Value {
    let Ok(file) = fs::File::open(path) else {
        return Value::Null;
    };
    let mut raw = Vec::new();
    if file
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut raw)
        .is_err()
        || (raw.len() as u64) > MAX_SETTINGS_BYTES
    {
        return Value::Null;
    }
    let Ok(Value::Object(mut doc)) = serde_json::from_slice(&raw) else {
        return Value::Null;
    };
    match doc.remove("settings") {
        None => Value::Object(doc),
        Some(settings @ Value::Object(_)) => settings,
        Some(_) => Value::Null,
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PixelRect {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
}

#[cfg(any(windows, test))]
impl PixelRect {
    pub(super) const fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    pub(super) const fn width(self) -> i32 {
        self.right - self.left
    }

    pub(super) const fn height(self) -> i32 {
        self.bottom - self.top
    }
}

#[cfg(any(windows, test))]
pub(super) fn clamp_dpi(dpi: u32) -> u32 {
    dpi.clamp(MIN_DPI, MAX_DPI)
}

#[cfg(any(windows, test))]
pub(super) fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let d = clamp_dpi(dpi) as i64;
    let scaled = (dip as i64) * d;
    let half = (DEFAULT_DPI / 2) as i64;
    let rounded = if scaled >= 0 {
        (scaled + half) / (DEFAULT_DPI as i64)
    } else {
        (scaled - half) / (DEFAULT_DPI as i64)
    };
    rounded as i32
}

#[cfg(any(windows, test))]
pub(super) fn font_height(pt: i32, dpi: u32) -> i32 {
    let d = clamp_dpi(dpi) as i64;
    -(((pt as i64) * d + 36) / 72) as i32
}

#[cfg(any(windows, test))]
pub(super) const fn center_in_work_area(work: PixelRect, win_w: i32, win_h: i32) -> (i32, i32) {
    let x = work.left + (work.width() - win_w) / 2;
    let y = work.top + (work.height() - win_h) / 2;
    (x, y)
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LayoutMetrics {
    pub(super) dpi: u32,
    pub(super) client_w: i32,
    pub(super) client_h: i32,
    pub(super) icon: PixelRect,
    pub(super) title: PixelRect,
    pub(super) version: PixelRect,
    pub(super) stage: PixelRect,
    pub(super) progress_track: PixelRect,
    pub(super) hint: PixelRect,
    pub(super) quit_button: PixelRect,
    pub(super) radius: i32,
}

#[cfg(any(windows, test))]
impl LayoutMetrics {
    pub(super) fn for_dpi(dpi: u32) -> Self {
        let dpi = clamp_dpi(dpi);
        let s = |dip: i32| scale_dip(dip, dpi);
        let client_w = s(CLIENT_WIDTH_DIP);
        let client_h = s(CLIENT_HEIGHT_DIP);
        let pad = s(24);
        let content_w = client_w - pad * 2;
        let icon_size = s(32);
        let icon = PixelRect::new(pad, s(22), icon_size, icon_size);
        let title_x = icon.right + s(12);
        let ver_w = s(56);
        let title = PixelRect::new(title_x, s(22), client_w - pad - ver_w - title_x, icon_size);
        let version = PixelRect::new(client_w - pad - ver_w, s(22), ver_w, icon_size);
        let stage = PixelRect::new(pad, s(74), content_w, s(24));
        let progress_track = PixelRect::new(pad, s(106), content_w, s(7));
        let hint = PixelRect::new(pad, s(124), content_w, s(42));
        let btn_w = s(84);
        let btn_h = s(30);
        let quit_button = PixelRect::new(
            client_w - pad - btn_w,
            client_h - s(20) - btn_h,
            btn_w,
            btn_h,
        );
        Self {
            dpi,
            client_w,
            client_h,
            icon,
            title,
            version,
            stage,
            progress_track,
            hint,
            quit_button,
            radius: s(6),
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PaintSnapshot {
    pub(super) stage: Stage,
    pub(super) heavy: bool,
    pub(super) dark: bool,
    pub(super) locale: Locale,
    pub(super) dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StartupState {
    stage: Stage,
    heavy: bool,
    #[cfg(any(windows, test))]
    theme_mode: ThemeMode,
    #[cfg(any(windows, test))]
    dark: bool,
    #[cfg(any(windows, test))]
    locale: Locale,
    visible: bool,
    #[cfg(any(not(windows), test))]
    close_requested: bool,
    #[cfg(any(not(windows), test))]
    quit_requested: bool,
    destroyed: bool,
}

impl StartupState {
    #[cfg(any(windows, test))]
    pub(super) const fn new(theme_mode: ThemeMode, system_dark: bool, locale: Locale) -> Self {
        Self {
            stage: Stage::Bootstrap,
            heavy: false,
            theme_mode,
            dark: theme_mode.is_dark(system_dark),
            locale,
            visible: false,
            #[cfg(any(not(windows), test))]
            close_requested: false,
            #[cfg(any(not(windows), test))]
            quit_requested: false,
            destroyed: false,
        }
    }

    #[cfg(not(windows))]
    pub(super) const fn new_headless() -> Self {
        Self {
            stage: Stage::Bootstrap,
            heavy: false,
            #[cfg(test)]
            theme_mode: ThemeMode::System,
            #[cfg(test)]
            dark: false,
            #[cfg(test)]
            locale: Locale::En,
            visible: false,
            close_requested: false,
            quit_requested: false,
            destroyed: false,
        }
    }

    pub(super) fn update(&mut self, stage: &str, heavy: bool) -> bool {
        if self.destroyed {
            return false;
        }
        let Some(parsed) = Stage::from_wire(stage) else {
            return false;
        };
        if self.stage == parsed && self.heavy == heavy {
            return false;
        }
        self.stage = parsed;
        self.heavy = heavy;
        true
    }

    pub(super) fn set_visible(&mut self, visible: bool) -> bool {
        if self.destroyed || self.visible == visible {
            return false;
        }
        self.visible = visible;
        true
    }

    #[cfg(any(windows, test))]
    pub(super) fn refresh_system_theme(&mut self, system_dark: bool) -> bool {
        if self.destroyed || self.theme_mode != ThemeMode::System {
            return false;
        }
        let next = self.theme_mode.is_dark(system_dark);
        if self.dark == next {
            return false;
        }
        self.dark = next;
        true
    }

    #[cfg(test)]
    pub(super) fn request_close(&mut self) {
        self.close_requested = true;
    }

    #[cfg(test)]
    pub(super) fn request_quit(&mut self) {
        self.quit_requested = true;
    }

    #[cfg(any(not(windows), test))]
    pub(super) fn take_close(&mut self) -> bool {
        std::mem::replace(&mut self.close_requested, false)
    }

    #[cfg(any(not(windows), test))]
    pub(super) fn take_quit(&mut self) -> bool {
        std::mem::replace(&mut self.quit_requested, false)
    }

    pub(super) fn mark_destroyed(&mut self) {
        self.destroyed = true;
        self.visible = false;
    }

    #[cfg(any(windows, test))]
    pub(super) fn snapshot(&self, dpi: u32) -> PaintSnapshot {
        PaintSnapshot {
            stage: self.stage,
            heavy: self.heavy,
            dark: self.dark,
            locale: self.locale,
            dpi,
        }
    }

    #[cfg(any(windows, test))]
    pub(super) const fn is_dark(&self) -> bool {
        self.dark
    }

    #[cfg(any(windows, test))]
    pub(super) const fn is_visible(&self) -> bool {
        self.visible
    }

    #[cfg(test)]
    pub(super) const fn locale(&self) -> Locale {
        self.locale
    }

    #[cfg(test)]
    pub(super) const fn stage(&self) -> Stage {
        self.stage
    }

    #[cfg(test)]
    pub(super) const fn heavy(&self) -> bool {
        self.heavy
    }
}
