use crate::DesktopOsError;

pub const CAPTURE_MAX_WIDTH: u32 = 2560;
pub const CAPTURE_MAX_HEIGHT: u32 = 1600;
pub const UIA_MAX_NODES: u32 = 10_000;
pub const UIA_MAX_UTF8_BYTES: usize = 32_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum LinuxCaptureBackend {
    #[default]
    Auto = 0,
    X11 = 1,
    WaylandPortal = 2,
    Hyprland = 3,
    KdeScreenShot2 = 4,
    Niri = 5,
    GnomeExtension = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct CaptureRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl CaptureRect {
    /// Match coop_capture_fit_size, including half-up rounding for the shorter axis.
    pub fn image_size(self) -> Result<(u32, u32), DesktopOsError> {
        crate::native::fit(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowMetadata {
    pub window_id: Option<std::num::NonZeroUsize>,
    pub process_id: Option<std::num::NonZeroU32>,
    pub bounds: CaptureRect,
    pub title: String,
    pub image_width: u32,
    pub image_height: u32,
}

pub struct CapturedWindow {
    pub window: WindowMetadata,
    pub png: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct UiaAccessibilityPayload {
    tree_json: String,
    node_count: u32,
    pub truncated: bool,
}

impl UiaAccessibilityPayload {
    /// The extractor supplies complete JSON and the count visited during traversal.
    pub fn new(
        tree_json: String,
        node_count: u32,
        truncated: bool,
    ) -> Result<Self, DesktopOsError> {
        if node_count > UIA_MAX_NODES || tree_json.len() > UIA_MAX_UTF8_BYTES {
            return Err(DesktopOsError::AccessibilityLimit);
        }
        Ok(Self {
            tree_json,
            node_count,
            truncated,
        })
    }

    pub fn tree_json(&self) -> &str {
        &self.tree_json
    }

    pub fn node_count(&self) -> u32 {
        self.node_count
    }
}

pub trait SnapShotCaptureContract {
    fn capture_foreground_window(
        &self,
        backend: LinuxCaptureBackend,
    ) -> Result<CapturedWindow, DesktopOsError>;

    /// Only on opt-in. Recheck the captured window and PID before reading UIA.
    fn uia_extract_tree(
        &self,
        window: &WindowMetadata,
    ) -> Result<UiaAccessibilityPayload, DesktopOsError>;
}
