use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use super::StartupWindow;
use super::model::{
    IDM_QUIT, LayoutMetrics, Locale, PixelRect, Stage, StartupSettings, StartupState, ThemeMode,
    ThemePalette, center_in_work_area, clamp_dpi, font_height, hint_text, quit_button_text,
    resolve_locale, rgb_to_colorref, scale_dip,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct TempHome(pub(super) PathBuf);
impl TempHome {
    pub(super) fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "coop-startup-window-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("userdata"))?;
        Ok(Self(dir))
    }

    fn write_settings(&self, json: &str) -> Result<(), Box<dyn std::error::Error>> {
        fs::write(self.0.join("userdata").join("client-settings.json"), json)?;
        Ok(())
    }
}
impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn stage_whitelist_accepts_all_canonical_stages_and_rejects_untrusted_input() {
    let mut keys = BTreeSet::new();
    let mut prev_pct = 0u8;
    assert_eq!(Stage::ALL.len(), 25);
    for &stage in Stage::ALL {
        assert_eq!(Stage::from_wire(stage.wire_name()), Some(stage));
        assert!(
            keys.insert(stage.i18n_key()),
            "duplicate i18n key {}",
            stage.i18n_key()
        );
        assert!(stage.i18n_key().starts_with("desktop.startup.stage."));
        assert!(!stage.label(Locale::En).is_empty());
        assert!(!stage.label(Locale::Zh).is_empty());
        let pct = stage.progress_percent();
        assert!(pct > prev_pct && pct <= 100);
        prev_pct = pct;
    }
    assert_eq!(prev_pct, 100);
    let mut localized_hints = BTreeSet::new();
    for code in [
        "en", "zh-CN", "de", "es", "fr", "ja", "ko", "pt-BR", "ru", "sv",
    ] {
        let locale = resolve_locale(Some(code), None);
        assert!(!quit_button_text(locale).is_empty());
        assert!(localized_hints.insert(hint_text(locale, true)));
        assert_ne!(hint_text(locale, true), hint_text(locale, false));
        for stage in Stage::ALL {
            assert!(!stage.label(locale).is_empty());
        }
    }
    for bad in [
        "",
        " ",
        "unknown",
        "bootstrap ",
        "BOOTSTRAP",
        "../sqlite.open",
        "sqlite_migration\ninjected",
        "<script>alert(1)</script>",
    ] {
        assert_eq!(Stage::from_wire(bad), None, "must reject `{bad}`");
    }
}

#[test]
fn settings_resolve_theme_mode_and_locale_safely() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempHome::new("settings")?;
    assert_eq!(StartupSettings::load(&home.0).theme_mode, ThemeMode::System);

    home.write_settings(r#"{"appearanceMode":"dark","theme":"light","language":"zh-CN"}"#)?;
    let s1 = StartupSettings::load(&home.0);
    assert_eq!(s1.theme_mode, ThemeMode::Dark);
    assert_eq!(
        resolve_locale(s1.language.as_deref(), Some("en-US")),
        Locale::Zh
    );

    home.write_settings(r#"{"settings":{"theme":"light","language":"system"}}"#)?;
    let s2 = StartupSettings::load(&home.0);
    assert_eq!(s2.theme_mode, ThemeMode::Light);
    assert_eq!(
        resolve_locale(s2.language.as_deref(), Some("zh-Hans-CN")),
        Locale::Zh
    );
    assert_eq!(
        resolve_locale(s2.language.as_deref(), Some("en-US")),
        Locale::En
    );

    home.write_settings("{malformed json")?;
    assert_eq!(StartupSettings::load(&home.0).theme_mode, ThemeMode::System);

    let oversized = " ".repeat(300 * 1024);
    home.write_settings(&oversized)?;
    assert_eq!(StartupSettings::load(&home.0).theme_mode, ThemeMode::System);
    Ok(())
}

#[test]
fn state_machine_enforces_whitelist_idempotency_and_flag_consumption() {
    let mut st = StartupState::new(ThemeMode::System, true, Locale::Zh);
    assert_eq!(st.stage(), Stage::Bootstrap);
    assert!(!st.heavy());
    assert!(st.is_dark());
    assert_eq!(st.locale(), Locale::Zh);
    assert!(!st.is_visible());

    assert!(!st.update("bootstrap", false));
    assert!(!st.update("not.whitelisted", true));
    assert_eq!(st.stage(), Stage::Bootstrap);
    assert!(!st.heavy());

    assert!(st.update("sqlite_migration", true));
    assert!(!st.update("sqlite_migration", true));
    assert!(st.update("sqlite_migration", false));
    assert_eq!(st.stage(), Stage::SqliteMigration);
    assert!(!st.heavy());

    assert!(st.refresh_system_theme(false));
    assert!(!st.is_dark());
    assert!(!st.refresh_system_theme(false));

    assert!(st.set_visible(true));
    assert!(!st.set_visible(true));
    assert!(st.set_visible(false));

    st.request_close();
    assert!(st.take_close());
    assert!(!st.take_close());
    st.request_quit();
    assert!(st.take_quit());
    assert!(!st.take_quit());

    st.mark_destroyed();
    assert!(!st.update("gateway.serve", false));
    assert!(!st.set_visible(true));
    assert!(!st.refresh_system_theme(true));
}

#[test]
fn paint_snapshot_keeps_one_coherent_frame_across_stage_and_theme_changes() {
    let mut state = StartupState::new(ThemeMode::System, true, Locale::Zh);
    assert!(state.update("sqlite_migration", true));
    let migration = state.snapshot(144);
    assert!(state.refresh_system_theme(false));
    assert!(state.update("webview.init", false));
    let ready = state.snapshot(192);

    assert_eq!(migration.stage, Stage::SqliteMigration);
    assert!(migration.heavy && migration.dark);
    assert_eq!(migration.locale, Locale::Zh);
    assert_eq!(migration.dpi, 144);
    assert_eq!(ready.stage.wire_name(), "webview.init");
    assert!(!ready.heavy && !ready.dark);
    assert_eq!(ready.locale, migration.locale);
    assert_eq!(ready.dpi, 192);
}

#[test]
fn dpi_layout_and_theme_palettes_scale_cleanly_without_overlap() {
    assert_eq!(clamp_dpi(0), 96);
    assert_eq!(clamp_dpi(72), 96);
    assert_eq!(clamp_dpi(144), 144);
    assert_eq!(clamp_dpi(600), 384);
    assert_eq!(scale_dip(100, 96), 100);
    assert_eq!(scale_dip(100, 144), 150);
    assert_eq!(scale_dip(100, 192), 200);
    assert_eq!(font_height(12, 96), -16);
    assert_eq!(font_height(12, 144), -24);

    for dpi in [96u32, 120, 144, 192, 240, 384] {
        let m = LayoutMetrics::for_dpi(dpi);
        assert!(m.icon.right < m.title.left);
        assert!(m.title.right <= m.version.left);
        assert!(m.icon.bottom < m.stage.top);
        assert!(m.stage.bottom < m.progress_track.top);
        assert!(m.progress_track.bottom < m.hint.top);
        assert!(m.hint.bottom <= m.quit_button.top);
        assert!(m.quit_button.right < m.client_w);
        assert!(m.quit_button.bottom < m.client_h);
    }

    let (x, y) = center_in_work_area(PixelRect::new(-1920, 0, 1920, 1040), 420, 224);
    assert_eq!((x, y), (-1170, 408));

    let dark = ThemePalette::for_dark(true);
    let light = ThemePalette::for_dark(false);
    assert_eq!(dark.bg, rgb_to_colorref(0x12, 0x12, 0x13));
    assert_eq!(light.bg, rgb_to_colorref(0xF4, 0xF4, 0xF4));
    assert_ne!(dark.text_primary, light.text_primary);
    assert_ne!(hint_text(Locale::En, true), hint_text(Locale::En, false));
    assert_ne!(hint_text(Locale::Zh, true), hint_text(Locale::Zh, false));
    assert_eq!(quit_button_text(Locale::En), "Quit");
    assert_eq!(quit_button_text(Locale::Zh), "退出");
    assert_eq!(IDM_QUIT, 1002);
}

#[cfg(windows)]
#[test]
fn win32_window_handles_close_quit_dpi_theme_stages_and_drop()
-> Result<(), Box<dyn std::error::Error>> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, IsWindow, IsWindowVisible, SendMessageW, WM_CLOSE, WM_COMMAND, WM_DPICHANGED,
        WM_PAINT, WM_SETTINGCHANGE,
    };

    let home = TempHome::new("win32-dark")?;
    home.write_settings(r#"{"appearanceMode":"dark","language":"zh-CN"}"#)?;

    let mut win = StartupWindow::new(&home.0)?;
    let raw_hwnd = win.inner.hwnd();
    assert_ne!(raw_hwnd, 0);
    let hwnd = raw_hwnd as HWND;

    // SAFETY: `hwnd` is owned by `win` on this test thread.
    unsafe {
        assert_ne!(IsWindow(hwnd), 0);
        assert_eq!(IsWindowVisible(hwnd), 0);
        assert!(!GetDlgItem(hwnd, IDM_QUIT as i32).is_null());
    }
    assert!(win.inner.snapshot().dark);
    assert_eq!(win.inner.snapshot().locale, Locale::Zh);
    assert!(!win.take_close());
    assert!(!win.take_quit());

    // Whitelisted update succeeds; unknown stage is strictly ignored.
    win.update("sqlite_migration", true);
    assert_eq!(win.inner.snapshot().stage, Stage::SqliteMigration);
    assert!(win.inner.snapshot().heavy);
    win.update("untrusted.stage", false);
    assert_eq!(win.inner.snapshot().stage, Stage::SqliteMigration);
    assert!(win.inner.snapshot().heavy);

    // Show / hide lifecycle and paint path.
    win.show();
    assert!(win.inner.is_visible());
    // SAFETY: `hwnd` is live on this STA.
    unsafe {
        assert_ne!(IsWindowVisible(hwnd), 0);
        let _ = SendMessageW(hwnd, WM_PAINT, 0, 0);
    }
    win.show();
    win.hide();
    assert!(!win.inner.is_visible());
    // SAFETY: `hwnd` is live on this STA.
    unsafe {
        assert_eq!(IsWindowVisible(hwnd), 0);
    }

    // WM_CLOSE sets close flag without destroying the HWND.
    // SAFETY: sends synchronous WM_CLOSE to owned HWND.
    unsafe {
        let _ = SendMessageW(hwnd, WM_CLOSE, 0, 0);
        assert_ne!(IsWindow(hwnd), 0);
    }
    assert!(win.take_close());
    assert!(!win.take_close());

    // Unrelated command and non-zero notification codes must not set quit flag.
    // SAFETY: sends synchronous WM_COMMAND messages to owned HWND.
    unsafe {
        let _ = SendMessageW(hwnd, WM_COMMAND, 1001, 0);
        let _ = SendMessageW(hwnd, WM_COMMAND, IDM_QUIT | (6 << 16), 0);
    }
    assert!(!win.take_quit());

    // WM_COMMAND 1002 sets quit flag and consumes once.
    // SAFETY: sends synchronous WM_COMMAND 1002 to owned HWND.
    unsafe {
        let _ = SendMessageW(hwnd, WM_COMMAND, IDM_QUIT, 0);
    }
    assert!(win.take_quit());
    assert!(!win.take_quit());

    // WM_DPICHANGED updates DPI cleanly without re-entrancy issues.
    let suggested = RECT {
        left: 120,
        top: 120,
        right: 760,
        bottom: 520,
    };
    // SAFETY: `suggested` lives across synchronous SendMessageW.
    unsafe {
        let wp = (144usize << 16) | 144usize;
        let _ = SendMessageW(
            hwnd,
            WM_DPICHANGED,
            wp,
            std::ptr::from_ref(&suggested) as isize,
        );
        let _ = SendMessageW(hwnd, WM_SETTINGCHANGE, 0, 0);
    }
    assert_eq!(win.inner.dpi(), 144);

    // Light theme overrides dark mode cleanly on a second window instance.
    let light_home = TempHome::new("win32-light")?;
    light_home.write_settings(r#"{"appearanceMode":"light","language":"en"}"#)?;
    let light_win = StartupWindow::new(&light_home.0)?;
    assert!(!light_win.inner.snapshot().dark);
    assert_eq!(light_win.inner.snapshot().locale, Locale::En);
    let light_hwnd = light_win.inner.hwnd() as HWND;
    drop(light_win);
    drop(win);

    // Drop destroys both Win32 HWNDs cleanly.
    // SAFETY: queries IsWindow after Drop.
    unsafe {
        assert_eq!(IsWindow(hwnd), 0);
        assert_eq!(IsWindow(light_hwnd), 0);
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn win32_window_handles_owner_draw_button_and_external_destroy_safely()
-> Result<(), Box<dyn std::error::Error>> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetBkMode, GetDC,
        GetTextColor, ReleaseDC, SelectObject, SetTextColor,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, IsWindow, SendMessageW, WM_DRAWITEM,
    };

    #[repr(C)]
    struct RawDrawItem {
        ctl_type: u32,
        ctl_id: u32,
        item_id: u32,
        item_action: u32,
        item_state: u32,
        hwnd_item: HWND,
        hdc: *mut std::ffi::c_void,
        rc_item: RECT,
        item_data: usize,
    }

    let home = TempHome::new("win32-draw-destroy")?;
    let mut win = StartupWindow::new(&home.0)?;
    let hwnd = win.inner.hwnd() as HWND;
    for &stage in Stage::ALL {
        win.update(stage.wire_name(), stage == Stage::SqliteBackup);
        assert_eq!(win.inner.snapshot().stage, stage);
    }

    // Exercise WM_DRAWITEM on a real offscreen memory DC in both default and pressed+focused states.
    // SAFETY: creates and releases temporary screen-compatible DC & bitmap on this STA thread.
    let (valid, mode, results) = unsafe {
        let screen = GetDC(hwnd);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, 100, 40);
        let prev = SelectObject(mem, bmp);
        let mode = GetBkMode(mem);
        let _ = SetTextColor(mem, 0x0012_3456);
        let results = [0u32, 0x0011u32].map(|state| {
            let dis = RawDrawItem {
                ctl_type: 4,
                ctl_id: IDM_QUIT as u32,
                item_id: 0,
                item_action: 1,
                item_state: state,
                hwnd_item: std::ptr::null_mut(),
                hdc: mem,
                rc_item: RECT {
                    left: 0,
                    top: 0,
                    right: 84,
                    bottom: 30,
                },
                item_data: 0,
            };
            let res = SendMessageW(
                hwnd,
                WM_DRAWITEM,
                IDM_QUIT,
                std::ptr::from_ref(&dis) as isize,
            );
            (res, GetBkMode(mem), GetTextColor(mem))
        });
        let _ = SelectObject(mem, prev);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        let _ = ReleaseDC(hwnd, screen);
        (!screen.is_null() && !prev.is_null(), mode, results)
    };
    assert!(valid);
    assert_eq!(results, [(1, mode, 0x0012_3456); 2]);

    // Simulate external HWND destruction and verify all methods + Drop remain safe no-ops.
    // SAFETY: destroys owned test HWND to test post-WM_NCDESTROY safety.
    unsafe {
        let _ = DestroyWindow(hwnd);
        assert_eq!(IsWindow(hwnd), 0);
    }
    win.update("gateway.bind", false);
    win.show();
    win.hide();
    assert!(!win.take_close());
    assert!(!win.take_quit());
    drop(win);
    Ok(())
}
