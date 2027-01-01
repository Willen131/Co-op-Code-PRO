//! Pure Win32/GDI DPI-aware startup splash window with dark/light theme and whitelisted stages.
//! Zero timers or polling; parent owns the message pump, 300ms reveal threshold, and suppression.

use std::path::Path;

#[cfg(any(windows, test))]
mod labels;
mod model;
mod stages;
#[cfg(windows)]
mod win32;

#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(crate) struct StartupWindow {
    inner: win32::Win32StartupWindow,
}

#[cfg(not(windows))]
pub(crate) struct StartupWindow {
    state: model::StartupState,
}

pub(crate) fn canonical_stage(name: &str) -> Option<&'static str> {
    stages::Stage::from_wire(name).map(stages::Stage::wire_name)
}

impl StartupWindow {
    #[cfg(windows)]
    pub(crate) fn label(&self) -> &'static str {
        let snapshot = self.inner.snapshot();
        snapshot.stage.label(snapshot.locale)
    }

    pub(crate) fn new(home: &Path) -> Result<Self, String> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: win32::Win32StartupWindow::new(home)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = home;
            Ok(Self {
                state: model::StartupState::new_headless(),
            })
        }
    }

    pub(crate) fn update(&mut self, stage: &str, heavy: bool) {
        #[cfg(windows)]
        {
            self.inner.update(stage, heavy);
        }
        #[cfg(not(windows))]
        {
            let _ = self.state.update(stage, heavy);
        }
    }

    pub(crate) fn show(&mut self) {
        #[cfg(windows)]
        {
            self.inner.show();
        }
        #[cfg(not(windows))]
        {
            let _ = self.state.set_visible(true);
        }
    }

    pub(crate) fn hide(&mut self) {
        #[cfg(windows)]
        {
            self.inner.hide();
        }
        #[cfg(not(windows))]
        {
            let _ = self.state.set_visible(false);
        }
    }

    pub(crate) fn take_close(&mut self) -> bool {
        #[cfg(windows)]
        {
            self.inner.take_close()
        }
        #[cfg(not(windows))]
        {
            self.state.take_close()
        }
    }

    pub(crate) fn take_quit(&mut self) -> bool {
        #[cfg(windows)]
        {
            self.inner.take_quit()
        }
        #[cfg(not(windows))]
        {
            self.state.take_quit()
        }
    }
}

impl Drop for StartupWindow {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            self.inner.destroy();
        }
        #[cfg(not(windows))]
        {
            self.state.mark_destroyed();
        }
    }
}
