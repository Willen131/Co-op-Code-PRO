//! Cold-start STA pump. Progress is a bounded, coalescing mailbox.
//! There is a single deadline for revealing a slow foreground launch.
use super::{HostFailure, HostUi, startup_backend, startup_window};
use coop_desktop::native_host::{PlatformPumpSignal, signal_ui_wake};
use coop_desktop::single_instance::Primary;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DELAY: Duration = Duration::from_millis(300);

struct Stage {
    name: &'static str,
    heavy: bool,
    saw_heavy: bool,
}

#[derive(Clone, Default)]
pub(super) struct Progress(Arc<Mutex<Option<Stage>>>);

impl Progress {
    pub fn record(&self, name: &str, heavy: bool) {
        let Some(name) = startup_window::canonical_stage(name) else {
            return;
        };
        let mut pending = self.0.lock();
        let wake = pending.is_none();
        let saw_heavy = heavy || pending.as_ref().is_some_and(|p| p.saw_heavy);
        *pending = Some(Stage {
            name,
            heavy,
            saw_heavy,
        });
        drop(pending);
        if wake {
            signal_ui_wake();
        }
    }
}

struct Demand {
    started: Instant,
    tray: bool,
    visible: bool,
    seen: u64,
}

impl Demand {
    fn activate(&mut self, count: u64, restore: bool) -> bool {
        if self.seen == count && !restore {
            return false;
        }
        self.seen = count;
        self.tray = false;
        true
    }

    fn delay(&self, now: Instant) -> Option<Duration> {
        (!self.tray && !self.visible)
            .then(|| DELAY.saturating_sub(now.saturating_duration_since(self.started)))
    }
}

type Splash = Rc<RefCell<startup_window::StartupWindow>>;

pub(super) struct StartupPump<'a> {
    ui: &'a HostUi,
    splash: Option<Splash>,
    demand: Demand,
    progress: Progress,
    quitting: bool,
    #[cfg(windows)]
    nested: Option<coop_desktop::tray_icon::startup::NestedStartup>,
}

type Ready = Result<Option<startup_backend::Prepared>, HostFailure>;

impl<'a> StartupPump<'a> {
    pub fn new(ui: &'a HostUi, home: &Path, interactive: bool, tray: bool) -> Self {
        let started = Instant::now();
        let splash = (cfg!(windows) && interactive)
            .then(|| {
                startup_window::StartupWindow::new(home)
                    .inspect_err(|e| tracing::warn!(%e, "startup window unavailable"))
                    .ok()
                    .map(|window| Rc::new(RefCell::new(window)))
            })
            .flatten();
        let progress = Progress::default();
        progress.record("bootstrap", false);
        Self {
            ui,
            splash,
            progress,
            demand: Demand {
                started,
                tray,
                visible: false,
                seen: 0,
            },
            quitting: false,
            #[cfg(windows)]
            nested: None,
        }
    }

    pub fn progress(&self) -> Progress {
        self.progress.clone()
    }

    pub fn tray_start(&self) -> bool {
        self.demand.tray
    }

    pub fn quitting(&self) -> bool {
        self.quitting
    }

    fn update(&mut self, primary: &mut Primary, reveal: bool) -> Option<Duration> {
        if self.quitting {
            return None;
        }
        let signal = HostUi::take_signal();
        let mut quit = signal == PlatformPumpSignal::Quit;
        let mut close = signal == PlatformPumpSignal::CloseToTray;
        if let Some(splash) = &self.splash {
            let mut window = splash.borrow_mut();
            quit |= window.take_quit();
            close |= window.take_close();
        }
        let count = primary.startup_activation_count();
        let activate = self
            .demand
            .activate(count, signal == PlatformPumpSignal::RestoreFromTray);
        if quit || close {
            if let Some(splash) = &self.splash {
                splash.borrow_mut().hide();
            }
            self.demand.visible = false;
            self.demand.tray = true;
            primary.hide_through_activation(count);
            if quit || !self.ui.tray_active() {
                self.quitting = true;
                primary.begin_shutdown();
                return None;
            }
        }
        let stage = self.progress.0.lock().take();
        let splash = self.splash.as_ref()?;
        if let Some(stage) = &stage {
            splash.borrow_mut().update(stage.name, stage.heavy);
            #[cfg(windows)]
            self.ui
                .set_tooltip(&format!("Co-op Code - {}", splash.borrow().label()));
        }
        let remaining = self.demand.delay(Instant::now());
        let due = remaining == Some(Duration::ZERO) || stage.is_some_and(|s| s.saw_heavy);
        if reveal && !self.demand.tray && (activate || (!self.demand.visible && due)) {
            splash.borrow_mut().show();
            self.demand.visible = true;
            return None;
        }
        remaining
    }

    pub fn run(
        &mut self,
        rt: &tokio::runtime::Runtime,
        primary: &mut Primary,
        task: impl Future<Output = Ready> + Send + 'static,
        prepare_surface: impl FnOnce(),
    ) -> Ready {
        #[cfg(not(windows))]
        {
            let _ = (primary, prepare_surface);
            rt.block_on(task)
        }
        #[cfg(windows)]
        {
            let worker = rt.spawn(task);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            // Joining separately guarantees a final wake even when the worker panics.
            rt.spawn(async move {
                let result = worker
                    .await
                    .map_err(startup_backend::worker_failed)
                    .and_then(|r| r);
                let _ = tx.send(result);
                signal_ui_wake();
            });
            // Start work on the owning STA while the supervisor is locating
            // the server. STA completions arrive through this same message loop.
            prepare_surface();
            loop {
                let more = self.ui.dispatch_messages();
                let delay = self.update(primary, true);
                match rx.try_recv() {
                    Ok(result) if self.quitting => {
                        if let Ok(Some(ready)) = result {
                            startup_backend::cancel(rt, ready.supervisor)?;
                        }
                        return Ok(None);
                    }
                    Ok(result) => return result,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return Err(HostFailure::Desktop(
                            "Desktop startup worker stopped.",
                            String::new(),
                        ));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                if !more && !self.ui.wait(delay) {
                    primary.begin_shutdown();
                    // Keep the election lock until the worker retires its child.
                    if let Ok(Ok(Some(ready))) = rx.recv() {
                        startup_backend::cancel(rt, ready.supervisor)?;
                    }
                    return Err(HostFailure::Desktop(
                        "Windows UI wake event failed.",
                        String::new(),
                    ));
                }
            }
        }
    }

    pub fn begin_webview(&mut self, primary: &mut Primary) {
        self.progress.record("webview.init", false);
        let delay = self.update(primary, true);
        #[cfg(windows)]
        if let Some(splash) = self.splash.clone() {
            self.nested = Some(self.ui.nested_startup(delay, move || {
                if let Ok(mut window) = splash.try_borrow_mut() {
                    window.show();
                }
            }));
        }
        #[cfg(not(windows))]
        let _ = delay;
    }

    pub fn end_webview(&mut self, primary: &mut Primary) {
        #[cfg(windows)]
        {
            self.nested.take();
            self.ui.dispatch_messages();
        }
        self.update(primary, false);
        if let Some(splash) = &self.splash {
            splash.borrow_mut().hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_slow_foreground_launch_has_a_deadline() {
        let started = Instant::now();
        let mut demand = Demand {
            started,
            tray: false,
            visible: false,
            seen: 0,
        };
        assert_eq!(demand.delay(started), Some(Duration::from_millis(300)));
        assert_eq!(demand.delay(started + DELAY), Some(Duration::ZERO));
        demand.visible = true;
        assert_eq!(demand.delay(started + DELAY), None);
        demand.tray = true;
        demand.visible = false;
        assert_eq!(demand.delay(started + DELAY), None);
        assert!(demand.activate(2, false));
        assert!(!demand.tray);
        demand.tray = true;
        assert!(!demand.activate(2, false));
        assert!(demand.tray);
        assert!(demand.activate(3, false));
        assert!(!demand.tray);
        assert!(demand.activate(3, true));
    }

    #[test]
    fn heavy_transition_survives_coalescing_without_raw_stage_leaks() -> Result<(), &'static str> {
        let progress = Progress::default();
        progress.record("profile-secret", true);
        assert!(progress.0.lock().is_none());
        progress.record("sqlite_migration", true);
        progress.record("gateway.serve", false);
        progress.record("api-key", true);
        let last = progress.0.lock().take().ok_or("missing startup progress")?;
        assert_eq!(last.name, "gateway.serve");
        assert!(!last.heavy);
        assert!(last.saw_heavy);
        Ok(())
    }
}
