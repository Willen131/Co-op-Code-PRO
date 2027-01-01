//! While WebView2 pumps the STA internally, only the splash may be raised.
//! All controller operations, including close and quit, stay in the outer loop.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP};

pub(super) const WM_ACTIVATION: u32 = WM_APP + 4;
pub(super) const DELAY_TIMER: usize = 0x5354;
static TARGET: AtomicUsize = AtomicUsize::new(0);
type Raise = Rc<dyn Fn()>;

thread_local! {
    static RAISE: RefCell<Option<Raise>> = const { RefCell::new(None) };
}

pub struct NestedStartup(HWND);

impl NestedStartup {
    pub(crate) fn enter(hwnd: HWND, delay: Option<Duration>, raise: impl Fn() + 'static) -> Self {
        RAISE.set(Some(Rc::new(raise)));
        TARGET.store(hwnd as usize, Ordering::Release);
        if let Some(delay) = delay.filter(|_| !hwnd.is_null()) {
            let ms = delay.as_millis().clamp(1, 300) as u32;
            // SAFETY: timer belongs to the current thread's persistent tray HWND.
            if unsafe { SetTimer(hwnd, DELAY_TIMER, ms, None) } == 0 {
                tracing::warn!("cannot arm startup delay during WebView initialization");
            }
        }
        Self(hwnd)
    }
}

pub(crate) fn nested() -> bool {
    RAISE.with_borrow(Option::is_some)
}

pub(crate) fn activate() {
    let hwnd = TARGET.load(Ordering::Acquire) as HWND;
    if !hwnd.is_null() {
        // SAFETY: no pointers or private data are transmitted.
        unsafe { PostMessageW(hwnd, WM_ACTIVATION, 0, 0) };
    }
}

pub(super) fn show(hwnd: HWND) {
    if hwnd as usize == TARGET.load(Ordering::Acquire) {
        // SAFETY: callback is on the owning STA. Disarm before reentry.
        unsafe { KillTimer(hwnd, DELAY_TIMER) };
        if let Some(raise) = RAISE.with_borrow(Clone::clone) {
            raise();
        }
    }
}

impl Drop for NestedStartup {
    fn drop(&mut self) {
        TARGET.store(0, Ordering::Release);
        RAISE.set(None);
        if !self.0.is_null() {
            // SAFETY: scoped inside the tray HWND lifetime.
            unsafe { KillTimer(self.0, DELAY_TIMER) };
        }
    }
}
