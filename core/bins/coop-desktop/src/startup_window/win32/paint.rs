//! Double-buffered Win32/GDI renderer and RAII GDI handle guards for StartupWindow.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::ptr;

use windows_sys::Win32::Foundation::{HMODULE, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CLR_INVALID,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FF_SWISS,
    FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, FillRect, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DestroyIcon, DrawIconEx, GetClientRect, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW,
};

use super::super::model::{
    LayoutMetrics, PaintSnapshot, PixelRect, ThemePalette, font_height, hint_text,
    quit_button_text, scale_dip,
};

pub(super) const IDI_APP_ICON: usize = 101;
pub(super) const ODS_SELECTED: u32 = 0x0001;
pub(super) const ODS_FOCUS: u32 = 0x0010;

#[repr(C)]
pub(super) struct DrawItemStruct {
    pub(super) _ctl_type: u32,
    pub(super) ctl_id: u32,
    pub(super) _item_id: u32,
    pub(super) _item_action: u32,
    pub(super) item_state: u32,
    pub(super) _hwnd_item: HWND,
    pub(super) hdc: HDC,
    pub(super) rc_item: RECT,
    pub(super) _item_data: usize,
}

pub(super) fn wide_nul(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

pub(super) fn to_win_rect(r: PixelRect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

pub(super) struct FontGuard(HFONT);
impl FontGuard {
    fn create(height: i32, weight: u32) -> Self {
        let face = wide_nul("Segoe UI");
        // SAFETY: valid static font parameters and null-terminated UTF-16 face name.
        let handle = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_DEFAULT_PRECIS.into(),
                CLIP_DEFAULT_PRECIS.into(),
                CLEARTYPE_QUALITY.into(),
                (DEFAULT_PITCH | FF_SWISS) as u32,
                face.as_ptr(),
            )
        };
        Self(handle)
    }

    pub(super) fn raw(&self) -> HFONT {
        self.0
    }
}
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this HFONT created by CreateFontW.
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

pub(super) struct IconGuard(HICON);
impl IconGuard {
    fn load_resource(instance: HMODULE, size: i32) -> Self {
        // SAFETY: loads embedded resource IDI_APP_ICON (101) if linked; returns null otherwise.
        let handle = unsafe {
            LoadImageW(
                instance,
                IDI_APP_ICON as *const u16,
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) as HICON
        };
        Self(handle)
    }

    pub(super) fn raw(&self) -> HICON {
        self.0
    }
}
impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this non-shared HICON loaded with LR_DEFAULTCOLOR.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct BrushGuard(HBRUSH);
impl BrushGuard {
    fn solid(color: u32) -> Self {
        // SAFETY: CreateSolidBrush takes a COLORREF and returns an owned HBRUSH.
        Self(unsafe { CreateSolidBrush(color) })
    }
}
impl Drop for BrushGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this HBRUSH.
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct PenGuard(HPEN);
impl PenGuard {
    fn solid(width: i32, color: u32) -> Self {
        // SAFETY: CreatePen creates an owned HPEN.
        Self(unsafe { CreatePen(PS_SOLID, width.max(1), color) })
    }
}
impl Drop for PenGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this HPEN.
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct PaintGuard {
    hwnd: HWND,
    ps: PAINTSTRUCT,
}

impl Drop for PaintGuard {
    fn drop(&mut self) {
        // SAFETY: paired with a successful BeginPaint on this STA, including on unwind.
        unsafe {
            let _ = EndPaint(self.hwnd, &self.ps);
        }
    }
}

struct MemDcGuard(HDC);
impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this memory DC created by CreateCompatibleDC.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owns this compatible bitmap after deselection.
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct SelectedObjGuard {
    hdc: HDC,
    prev: HGDIOBJ,
}
impl SelectedObjGuard {
    unsafe fn select(hdc: HDC, obj: HGDIOBJ) -> Option<Self> {
        if hdc.is_null() || obj.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `hdc` and `obj` are valid for the guard lifetime.
        let prev = unsafe { SelectObject(hdc, obj) };
        if prev.is_null() {
            None
        } else {
            Some(Self { hdc, prev })
        }
    }
}
impl Drop for SelectedObjGuard {
    fn drop(&mut self) {
        // SAFETY: restores the previously selected GDI object before deletion.
        unsafe {
            let _ = SelectObject(self.hdc, self.prev);
        }
    }
}

pub(super) struct GdiResources {
    pub(super) title_font: FontGuard,
    pub(super) stage_font: FontGuard,
    pub(super) hint_font: FontGuard,
    pub(super) logo_icon: IconGuard,
    pub(super) small_icon: IconGuard,
}

impl GdiResources {
    pub(super) fn create(instance: HMODULE, dpi: u32) -> Self {
        let logo_px = scale_dip(32, dpi);
        let small_px = scale_dip(16, dpi);
        Self {
            title_font: FontGuard::create(font_height(14, dpi), FW_SEMIBOLD),
            stage_font: FontGuard::create(font_height(10, dpi), FW_MEDIUM),
            hint_font: FontGuard::create(font_height(9, dpi), FW_NORMAL),
            logo_icon: IconGuard::load_resource(instance, logo_px),
            small_icon: IconGuard::load_resource(instance, small_px),
        }
    }
}

fn draw_rounded_box(hdc: HDC, r: RECT, radius: i32, fill: u32, border: u32) {
    let brush = BrushGuard::solid(fill);
    let pen = PenGuard::solid(1, border);
    // SAFETY: `hdc` is a valid paint/memory DC and GDI guards restore selection before drop.
    unsafe {
        let _b = SelectedObjGuard::select(hdc, brush.0);
        let _p = SelectedObjGuard::select(hdc, pen.0);
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    }
}

fn draw_text(hdc: HDC, font: HFONT, color: u32, text: &str, rect: PixelRect, flags: u32) {
    let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let mut win_rect = to_win_rect(rect);
    // SAFETY: `hdc` and `font` are valid; `wide` lives across `DrawTextW`.
    unsafe {
        let _f = SelectedObjGuard::select(hdc, font);
        let mode = SetBkMode(hdc, TRANSPARENT as i32);
        let previous = SetTextColor(hdc, color);
        let _ = DrawTextW(
            hdc,
            wide.as_mut_ptr(),
            wide.len() as i32,
            &mut win_rect,
            flags,
        );
        // WM_DRAWITEM supplies a borrowed DC which the parent control reuses.
        if previous != CLR_INVALID {
            let _ = SetTextColor(hdc, previous);
        }
        if mode != 0 {
            let _ = SetBkMode(hdc, mode);
        }
    }
}

fn paint_surface(hdc: HDC, client: RECT, snap: PaintSnapshot, gdi: &GdiResources) {
    let palette = ThemePalette::for_dark(snap.dark);
    let layout = LayoutMetrics::for_dpi(snap.dpi);
    let bg = BrushGuard::solid(palette.bg);
    // SAFETY: `hdc` is our owned memory or paint DC.
    unsafe {
        let _ = FillRect(hdc, &client, bg.0);
    }
    if !gdi.logo_icon.raw().is_null() {
        // SAFETY: draws loaded app icon within `layout.icon` bounds.
        unsafe {
            let _ = DrawIconEx(
                hdc,
                layout.icon.left,
                layout.icon.top,
                gdi.logo_icon.raw(),
                layout.icon.width(),
                layout.icon.height(),
                0,
                ptr::null_mut(),
                DI_NORMAL,
            );
        }
    } else {
        let badge_color = if snap.heavy {
            palette.heavy_accent
        } else {
            palette.accent
        };
        draw_rounded_box(
            hdc,
            to_win_rect(layout.icon),
            layout.radius,
            badge_color,
            badge_color,
        );
        draw_text(
            hdc,
            gdi.title_font.raw(),
            palette.badge_fg,
            "C",
            layout.icon,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }
    draw_text(
        hdc,
        gdi.title_font.raw(),
        palette.text_primary,
        "Co-op Code",
        layout.title,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    let ver_label = concat!("v", env!("CARGO_PKG_VERSION"));
    draw_text(
        hdc,
        gdi.hint_font.raw(),
        palette.text_secondary,
        ver_label,
        layout.version,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text(
        hdc,
        gdi.stage_font.raw(),
        palette.text_primary,
        snap.stage.label(snap.locale),
        layout.stage,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    let track = to_win_rect(layout.progress_track);
    let track_r = layout.progress_track.height();
    draw_rounded_box(hdc, track, track_r, palette.track, palette.track);
    let pct = i32::from(snap.stage.progress_percent());
    let fill_w = ((layout.progress_track.width() * pct) / 100).max(track_r);
    let fill_rect = RECT {
        left: track.left,
        top: track.top,
        right: (track.left + fill_w).min(track.right),
        bottom: track.bottom,
    };
    let bar_color = if snap.heavy {
        palette.heavy_accent
    } else {
        palette.accent
    };
    draw_rounded_box(hdc, fill_rect, track_r, bar_color, bar_color);
    draw_text(
        hdc,
        gdi.hint_font.raw(),
        palette.text_secondary,
        hint_text(snap.locale, snap.heavy),
        layout.hint,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );
}

pub(super) fn paint_window(hwnd: HWND, snap: PaintSnapshot, gdi: &GdiResources) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: called strictly from WM_PAINT on the window's STA thread; paired with EndPaint.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    let _paint = PaintGuard { hwnd, ps };
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is live during WM_PAINT.
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);
    // SAFETY: release the selection and memory DC before deleting the bitmap.
    unsafe {
        let bmp = BitmapGuard(CreateCompatibleBitmap(hdc, w, h));
        if !bmp.0.is_null() {
            let mem = MemDcGuard(CreateCompatibleDC(hdc));
            if let Some(_selection) = SelectedObjGuard::select(mem.0, bmp.0) {
                paint_surface(mem.0, client, snap, gdi);
                if BitBlt(hdc, 0, 0, w, h, mem.0, 0, 0, SRCCOPY) != 0 {
                    return;
                }
            }
        }
    }
    paint_surface(hdc, client, snap, gdi);
}

pub(super) fn draw_quit_button(dis: &DrawItemStruct, snap: PaintSnapshot, gdi: &GdiResources) {
    if dis.hdc.is_null() {
        return;
    }
    let palette = ThemePalette::for_dark(snap.dark);
    let layout = LayoutMetrics::for_dpi(snap.dpi);
    let pressed = (dis.item_state & ODS_SELECTED) != 0;
    let fill = if pressed {
        palette.surface_pressed
    } else {
        palette.surface
    };
    draw_rounded_box(dis.hdc, dis.rc_item, layout.radius, fill, palette.border);
    let rect = PixelRect {
        left: dis.rc_item.left,
        top: dis.rc_item.top,
        right: dis.rc_item.right,
        bottom: dis.rc_item.bottom,
    };
    draw_text(
        dis.hdc,
        gdi.hint_font.raw(),
        palette.text_primary,
        quit_button_text(snap.locale),
        rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    if (dis.item_state & ODS_FOCUS) != 0 {
        let inset = scale_dip(3, snap.dpi).max(1);
        let focus = RECT {
            left: dis.rc_item.left + inset,
            top: dis.rc_item.top + inset,
            right: dis.rc_item.right - inset,
            bottom: dis.rc_item.bottom - inset,
        };
        // SAFETY: `dis.hdc` is valid for the duration of WM_DRAWITEM.
        unsafe {
            let _ = DrawFocusRect(dis.hdc, &focus);
        }
    }
}
