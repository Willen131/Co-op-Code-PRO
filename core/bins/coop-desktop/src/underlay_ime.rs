//! @layer L4
//! @purpose Win32 OSR Chinese IME message bridge (`WM_IME_*`/`WM_CHAR` -> `Coop.ime*`) and candidate window tracking
//! @invariants RAII `ImcGuard` always releases `HIMC`; dynamically loads `imm32.dll`; zero `unwrap()`/`expect()`
//! @public-surface WM_CHAR, WM_IME_STARTCOMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_COMPOSITION, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, ImeCompositionSnapshot, Win32ImeBridge

use coop_preview_engine::underlay::SurfaceLease;
use coop_preview_engine::underlay_ime::{
    ImeCandidatePlacement, ime_cancel_composition_rpc, ime_commit_text_rpc,
    ime_finish_composing_rpc, ime_set_composition_rpc, parse_ime_composition_range_changed,
    transform_osr_caret_to_host_physical,
};
use serde_json::Value;

pub const WM_CHAR: u32 = 0x0102;
pub const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
pub const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
pub const WM_IME_COMPOSITION: u32 = 0x010F;

pub const GCS_COMPSTR: usize = 0x0008;
pub const GCS_CURSORPOS: usize = 0x0080;
pub const GCS_RESULTSTR: usize = 0x0800;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeCompositionSnapshot {
    pub composition_text: Option<String>,
    pub cursor_pos: u32,
    pub result_text: Option<String>,
}

#[cfg(windows)]
mod win32_imm {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use coop_preview_engine::underlay_ime::ImeCandidatePlacement;

    pub const CFS_POINT: u32 = 0x0002;
    pub const CFS_CANDIDATEPOS: u32 = 0x0040;
    pub const CFS_EXCLUDE: u32 = 0x0080;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    pub struct CandidateForm {
        pub dw_index: u32,
        pub dw_style: u32,
        pub pt_current_pos: Point,
        pub rc_area: Rect,
    }

    #[repr(C)]
    pub struct CompositionForm {
        pub dw_style: u32,
        pub pt_current_pos: Point,
        pub rc_area: Rect,
    }

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
    }

    type ImmGetContextFn = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    type ImmReleaseContextFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    type ImmSetCandidateWindowFn = unsafe extern "system" fn(*mut c_void, *const CandidateForm) -> i32;
    type ImmSetCompositionWindowFn = unsafe extern "system" fn(*mut c_void, *const CompositionForm) -> i32;
    type ImmGetCompositionStringWFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> i32;

    struct Imm32Procs {
        get_context: ImmGetContextFn,
        release_context: ImmReleaseContextFn,
        set_candidate_window: ImmSetCandidateWindowFn,
        set_composition_window: ImmSetCompositionWindowFn,
        get_composition_string_w: ImmGetCompositionStringWFn,
    }

    fn load_imm32() -> Option<&'static Imm32Procs> {
        static PROCS: OnceLock<Option<Imm32Procs>> = OnceLock::new();
        PROCS
            .get_or_init(|| {
                let wide: Vec<u16> = "imm32.dll".encode_utf16().chain(std::iter::once(0)).collect();
                // SAFETY: Loads system `imm32.dll` exclusively from System32 and resolves IMM32 exports.
                unsafe {
                    let module = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                    if module.is_null() {
                        return None;
                    }
                    let get = |sym: &[u8]| {
                        let ptr = GetProcAddress(module, sym.as_ptr());
                        (!ptr.is_null()).then_some(ptr)
                    };
                    Some(Imm32Procs {
                        get_context: std::mem::transmute::<*const c_void, ImmGetContextFn>(get(b"ImmGetContext\0")?),
                        release_context: std::mem::transmute::<*const c_void, ImmReleaseContextFn>(get(b"ImmReleaseContext\0")?),
                        set_candidate_window: std::mem::transmute::<*const c_void, ImmSetCandidateWindowFn>(get(b"ImmSetCandidateWindow\0")?),
                        set_composition_window: std::mem::transmute::<*const c_void, ImmSetCompositionWindowFn>(get(b"ImmSetCompositionWindow\0")?),
                        get_composition_string_w: std::mem::transmute::<*const c_void, ImmGetCompositionStringWFn>(get(b"ImmGetCompositionStringW\0")?),
                    })
                }
            })
            .as_ref()
    }

    struct ImcGuard {
        procs: &'static Imm32Procs,
        hwnd: *mut c_void,
        himc: *mut c_void,
    }

    impl ImcGuard {
        fn acquire(hwnd: usize) -> Option<Self> {
            if hwnd == 0 {
                return None;
            }
            let procs = load_imm32()?;
            let raw_hwnd = hwnd as *mut c_void;
            // SAFETY: Acquires IMM input context for the live host HWND; released in Drop.
            let himc = unsafe { (procs.get_context)(raw_hwnd) };
            (!himc.is_null()).then_some(Self { procs, hwnd: raw_hwnd, himc })
        }

        fn read_utf16_string(&self, gcs_flag: u32) -> Option<String> {
            // SAFETY: First call queries byte length with null output buffer.
            let bytes = unsafe { (self.procs.get_composition_string_w)(self.himc, gcs_flag, std::ptr::null_mut(), 0) };
            if bytes <= 0 {
                return None;
            }
            let byte_len = usize::try_from(bytes).ok()?;
            let word_len = byte_len.div_ceil(2);
            let mut buf = vec![0u16; word_len];
            // SAFETY: Buffer has capacity >= `bytes` bytes for `ImmGetCompositionStringW`.
            let written = unsafe {
                (self.procs.get_composition_string_w)(
                    self.himc,
                    gcs_flag,
                    buf.as_mut_ptr() as *mut c_void,
                    byte_len as u32,
                )
            };
            if written <= 0 {
                return None;
            }
            let actual_words = (written as usize) / 2;
            Some(String::from_utf16_lossy(&buf[..actual_words.min(buf.len())]))
        }

        fn read_cursor_pos(&self) -> u32 {
            // SAFETY: `GCS_CURSORPOS` returns character offset directly in return value.
            let pos = unsafe {
                (self.procs.get_composition_string_w)(
                    self.himc,
                    super::GCS_CURSORPOS as u32,
                    std::ptr::null_mut(),
                    0,
                )
            };
            u32::try_from(pos).unwrap_or(0)
        }

        fn apply_placement(&self, placement: ImeCandidatePlacement) -> bool {
            let ex = placement.exclude_rect;
            let exclude_rect = Rect {
                left: ex.x,
                top: ex.y,
                right: ex.x.saturating_add(ex.width),
                bottom: ex.y.saturating_add(ex.height),
            };
            let cand_pos = CandidateForm {
                dw_index: 0,
                dw_style: CFS_CANDIDATEPOS,
                pt_current_pos: Point {
                    x: placement.candidate_x,
                    y: placement.candidate_y,
                },
                rc_area: exclude_rect,
            };
            let cand_exclude = CandidateForm {
                dw_index: 0,
                dw_style: CFS_EXCLUDE,
                pt_current_pos: Point {
                    x: placement.candidate_x,
                    y: placement.candidate_y,
                },
                rc_area: exclude_rect,
            };
            let comp_form = CompositionForm {
                dw_style: CFS_POINT,
                pt_current_pos: Point {
                    x: placement.composition_x,
                    y: placement.composition_y,
                },
                rc_area: exclude_rect,
            };
            // SAFETY: Passes stack-allocated `CANDIDATEFORM`/`COMPOSITIONFORM` to valid `HIMC`.
            unsafe {
                let r1 = (self.procs.set_candidate_window)(self.himc, &cand_pos);
                let r2 = (self.procs.set_candidate_window)(self.himc, &cand_exclude);
                let r3 = (self.procs.set_composition_window)(self.himc, &comp_form);
                r1 != 0 && r2 != 0 && r3 != 0
            }
        }
    }

    impl Drop for ImcGuard {
        fn drop(&mut self) {
            // SAFETY: Pairs every `ImmGetContext` with `ImmReleaseContext`.
            unsafe {
                let _ = (self.procs.release_context)(self.hwnd, self.himc);
            }
        }
    }

    pub fn read_composition_snapshot(hwnd: usize, lparam: usize) -> super::ImeCompositionSnapshot {
        let Some(guard) = ImcGuard::acquire(hwnd) else {
            return super::ImeCompositionSnapshot::default();
        };
        let composition_text = (lparam & super::GCS_COMPSTR != 0)
            .then(|| guard.read_utf16_string(super::GCS_COMPSTR as u32))
            .flatten();
        let cursor_pos = if lparam & super::GCS_CURSORPOS != 0 {
            guard.read_cursor_pos()
        } else {
            composition_text.as_deref().map_or(0, |s| s.chars().count() as u32)
        };
        let result_text = (lparam & super::GCS_RESULTSTR != 0)
            .then(|| guard.read_utf16_string(super::GCS_RESULTSTR as u32))
            .flatten();
        super::ImeCompositionSnapshot {
            composition_text,
            cursor_pos,
            result_text,
        }
    }

    pub fn apply_candidate_placement(hwnd: usize, placement: ImeCandidatePlacement) -> bool {
        ImcGuard::acquire(hwnd).is_some_and(|guard| guard.apply_placement(placement))
    }
}

#[derive(Debug, Default)]
pub struct Win32ImeBridge {
    composing: bool,
    pending_surrogate: Option<u16>,
    last_placement: Option<ImeCandidatePlacement>,
}

impl Win32ImeBridge {
    pub const fn is_composing(&self) -> bool {
        self.composing
    }

    pub const fn last_placement(&self) -> Option<ImeCandidatePlacement> {
        self.last_placement
    }

    /// Translates a Win32 IME or `WM_CHAR` message using an explicit composition snapshot.
    pub fn translate_message_with_snapshot(
        &mut self,
        msg: u32,
        wparam: usize,
        lparam: usize,
        snapshot: &ImeCompositionSnapshot,
    ) -> Vec<Value> {
        match msg {
            WM_IME_STARTCOMPOSITION => {
                self.composing = true;
                self.pending_surrogate = None;
                Vec::new()
            }
            WM_IME_COMPOSITION => {
                let mut out = Vec::new();
                if lparam == 0 {
                    self.composing = false;
                    out.push(ime_cancel_composition_rpc());
                    return out;
                }
                if lparam & GCS_RESULTSTR != 0
                    && let Some(result) = snapshot.result_text.as_deref()
                    && !result.is_empty()
                {
                    out.push(ime_commit_text_rpc(result, None, None, 0));
                }
                if lparam & GCS_COMPSTR != 0 {
                    let comp = snapshot.composition_text.as_deref().unwrap_or("");
                    if comp.is_empty() {
                        out.push(ime_cancel_composition_rpc());
                        self.composing = false;
                    } else {
                        self.composing = true;
                        let cursor = snapshot.cursor_pos.min(comp.chars().count() as u32);
                        out.push(ime_set_composition_rpc(comp, cursor, cursor, cursor, None, None));
                    }
                }
                out
            }
            WM_IME_ENDCOMPOSITION => {
                let was_composing = self.composing;
                self.composing = false;
                if was_composing {
                    vec![ime_finish_composing_rpc(false)]
                } else {
                    vec![ime_cancel_composition_rpc()]
                }
            }
            WM_CHAR => self.translate_wm_char(wparam),
            _ => Vec::new(),
        }
    }

    fn translate_wm_char(&mut self, wparam: usize) -> Vec<Value> {
        let code_unit = (wparam & 0xFFFF) as u16;
        if (0xD800..=0xDBFF).contains(&code_unit) {
            self.pending_surrogate = Some(code_unit);
            return Vec::new();
        }
        let ch = if (0xDC00..=0xDFFF).contains(&code_unit) {
            let Some(high) = self.pending_surrogate.take() else {
                return Vec::new();
            };
            let combined = 0x10000
                + ((u32::from(high) - 0xD800) << 10)
                + (u32::from(code_unit) - 0xDC00);
            char::from_u32(combined)
        } else {
            self.pending_surrogate = None;
            char::from_u32(u32::from(code_unit))
        };
        let Some(ch) = ch.filter(|c| !c.is_control()) else {
            return Vec::new();
        };
        let mut buf = [0u8; 4];
        let text = ch.encode_utf8(&mut buf);
        vec![ime_commit_text_rpc(text, None, None, 0)]
    }

    /// Reads IMM32 state on Windows for `WM_IME_COMPOSITION` and emits `Coop.ime*` payloads.
    pub fn handle_win32_message(&mut self, hwnd: usize, msg: u32, wparam: usize, lparam: usize) -> Vec<Value> {
        #[cfg(windows)]
        let snapshot = if msg == WM_IME_COMPOSITION && lparam != 0 {
            win32_imm::read_composition_snapshot(hwnd, lparam)
        } else {
            ImeCompositionSnapshot::default()
        };
        #[cfg(not(windows))]
        let snapshot = {
            let _ = hwnd;
            ImeCompositionSnapshot::default()
        };
        self.translate_message_with_snapshot(msg, wparam, lparam, &snapshot)
    }

    /// Handles `Coop.imeCompositionRangeChanged`, updates candidate placement, and calls IMM32 on Windows.
    pub fn handle_composition_range_changed(
        &mut self,
        hwnd: Option<usize>,
        lease: &SurfaceLease,
        event_json: &Value,
    ) -> Option<ImeCandidatePlacement> {
        let parsed = parse_ime_composition_range_changed(event_json)?;
        let placement = transform_osr_caret_to_host_physical(lease, parsed.caret_rect, parsed.coordinate_space)?;
        self.last_placement = Some(placement);
        #[cfg(windows)]
        if let Some(raw_hwnd) = hwnd {
            let _ = win32_imm::apply_candidate_placement(raw_hwnd, placement);
        }
        #[cfg(not(windows))]
        let _ = hwnd;
        Some(placement)
    }
}
