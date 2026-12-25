use super::{LiveDesktopHostPort, Ordering, Value};

pub(super) fn system_dark() -> bool {
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn coop_system_dark() -> i32;
        }
        unsafe { coop_system_dark() != 0 }
    }
    #[cfg(not(windows))]
    false
}

pub(crate) fn resolve(value: &Value) -> bool {
    match value.as_str() {
        Some("dark") => true,
        Some("light") => false,
        _ => system_dark(),
    }
}

#[cfg(windows)]
pub(super) fn scheme(options: &Value) -> &'static str {
    match options["colorScheme"].as_str() {
        Some("dark") => "dark",
        Some("light") => "light",
        _ => "system",
    }
}

impl LiveDesktopHostPort {
    pub fn is_dark_theme(&self) -> bool {
        self.dark_theme.load(Ordering::Acquire)
    }

    #[cfg(windows)]
    pub(crate) fn sync_system_theme(&self) {
        let settings = self.read_client_settings();
        let mode = settings.get("appearanceMode").unwrap_or(&settings["theme"]);
        self.update_theme(resolve(mode));
    }

    #[cfg(windows)]
    pub(super) fn tab_dark(&self, scheme: &str) -> bool {
        scheme == "dark" || (scheme == "system" && self.dark_theme.load(Ordering::Acquire))
    }

    pub(super) fn update_theme(&self, dark: bool) {
        let changed = self.dark_theme.swap(dark, Ordering::AcqRel) != dark;
        self.window_actions.read().set_theme(dark);
        if changed {
            #[cfg(windows)]
            {
                self.sync_surface_theme(dark);
                self.sync_cef_theme();
            }
        }
    }
}
