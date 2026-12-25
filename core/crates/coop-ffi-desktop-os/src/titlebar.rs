use std::num::NonZeroU32;

pub const TITLEBAR_HEIGHT_DIP: u32 = 38;
pub const TITLEBAR_LUMINANCE_THRESHOLD: f64 = 0.179;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitlebarAppearance {
    pub bg_argb: u32,
    pub caption_buttons_width_dip: NonZeroU32,
}

impl TitlebarAppearance {
    pub const fn height_dip(&self) -> u32 {
        TITLEBAR_HEIGHT_DIP
    }

    pub fn symbol_rgb(&self) -> u32 {
        symbol_rgb(self.bg_argb)
    }
}

/// Relative luminance of the sRGB channels. The alpha byte is ignored.
pub fn relative_luminance(bg_argb: u32) -> f64 {
    fn linear(channel: u32) -> f64 {
        let srgb = f64::from(channel & 0xff) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(bg_argb >> 16) + 0.7152 * linear(bg_argb >> 8) + 0.0722 * linear(bg_argb)
}

pub fn symbol_rgb(bg_argb: u32) -> u32 {
    if relative_luminance(bg_argb) < TITLEBAR_LUMINANCE_THRESHOLD {
        0xf1f1f3
    } else {
        0x18181b
    }
}
