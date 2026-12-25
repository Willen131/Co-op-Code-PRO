//! @layer L3
//! @purpose OSR IME JSON-RPC wire encoders (`Coop.ime*`) and HiDPI caret-to-host candidate coordinate transform
//! @invariants Clamps transformed IME candidate windows into active physical `clip_rect`; zero `unwrap()`/`expect()`
//! @public-surface ImeCoordinateSpace, ImeCaretRect, ImeCandidatePlacement, ImeRangeChangedPayload, ime_set_composition_rpc, ime_commit_text_rpc, ime_finish_composing_rpc, ime_cancel_composition_rpc, parse_ime_composition_range_changed, transform_osr_caret_to_host_physical

use serde_json::{Value, json};

use crate::underlay::{IntRect, SurfaceLease};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ImeCoordinateSpace {
    #[default]
    Dip,
    Physical,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImeCaretRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImeRangeChangedPayload {
    pub tab_id: Option<String>,
    pub caret_rect: ImeCaretRect,
    pub coordinate_space: ImeCoordinateSpace,
    pub from: u32,
    pub to: u32,
}

/// Host-window client physical-pixel placement for Win32 `CANDIDATEFORM` & `COMPOSITIONFORM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeCandidatePlacement {
    pub candidate_x: i32,
    pub candidate_y: i32,
    pub composition_x: i32,
    pub composition_y: i32,
    pub exclude_rect: IntRect,
}

pub fn ime_set_composition_rpc(
    text: &str,
    cursor_pos: u32,
    selection_start: u32,
    selection_end: u32,
    replace_from: Option<u32>,
    replace_to: Option<u32>,
) -> Value {
    json!({
        "method": "Coop.imeSetComposition",
        "params": {
            "text": text,
            "cursorPos": cursor_pos,
            "selectionRange": { "from": selection_start, "to": selection_end },
            "replacementRange": {
                "from": replace_from.unwrap_or(u32::MAX),
                "to": replace_to.unwrap_or(u32::MAX),
            },
        }
    })
}

pub fn ime_commit_text_rpc(
    text: &str,
    replace_from: Option<u32>,
    replace_to: Option<u32>,
    relative_cursor_pos: i32,
) -> Value {
    json!({
        "method": "Coop.imeCommitText",
        "params": {
            "text": text,
            "replacementRange": {
                "from": replace_from.unwrap_or(u32::MAX),
                "to": replace_to.unwrap_or(u32::MAX),
            },
            "relativeCursorPos": relative_cursor_pos,
        }
    })
}

pub fn ime_finish_composing_rpc(keep_selection: bool) -> Value {
    json!({
        "method": "Coop.imeFinishComposingText",
        "params": { "keepSelection": keep_selection }
    })
}

pub fn ime_cancel_composition_rpc() -> Value {
    json!({
        "method": "Coop.imeCancelComposition",
        "params": {}
    })
}

fn parse_rect_obj(obj: &Value) -> Option<ImeCaretRect> {
    let x = obj.get("x").and_then(Value::as_f64)?;
    let y = obj.get("y").and_then(Value::as_f64)?;
    let width = obj.get("width").and_then(Value::as_f64).unwrap_or(1.0);
    let height = obj.get("height").and_then(Value::as_f64).unwrap_or(16.0);
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite()) {
        return None;
    }
    Some(ImeCaretRect {
        x,
        y,
        width: width.max(0.0),
        height: height.max(1.0),
    })
}

/// Parses a `Coop.imeCompositionRangeChanged` notification from `coop-cef-sidecar`.
pub fn parse_ime_composition_range_changed(event_json: &Value) -> Option<ImeRangeChangedPayload> {
    if event_json.get("method").and_then(Value::as_str) != Some("Coop.imeCompositionRangeChanged") {
        return None;
    }
    let params = event_json.get("params")?;
    let caret_rect = params
        .get("caretRect")
        .and_then(parse_rect_obj)
        .or_else(|| {
            params
                .get("characterBounds")
                .and_then(Value::as_array)
                .and_then(|arr| arr.last())
                .and_then(parse_rect_obj)
        })
        .or_else(|| params.get("bounds").and_then(parse_rect_obj))?;
    let coordinate_space = match params.get("coordinateSpace").and_then(Value::as_str) {
        Some("physical") => ImeCoordinateSpace::Physical,
        _ => ImeCoordinateSpace::Dip,
    };
    let range_obj = params.get("selectedRange").or_else(|| params.get("range"));
    let from = range_obj
        .and_then(|r| r.get("from"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let to = range_obj
        .and_then(|r| r.get("to"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(from);
    let tab_id = params.get("tabId").and_then(Value::as_str).map(str::to_owned);
    Some(ImeRangeChangedPayload {
        tab_id,
        caret_rect,
        coordinate_space,
        from,
        to,
    })
}

/// Transforms an OSR caret rectangle into host HWND client physical-pixel IME candidate placement.
pub fn transform_osr_caret_to_host_physical(
    lease: &SurfaceLease,
    caret: ImeCaretRect,
    space: ImeCoordinateSpace,
) -> Option<ImeCandidatePlacement> {
    if !lease.visible || !lease.dpr.is_finite() || lease.dpr <= 0.0 {
        return None;
    }
    let scale = match space {
        ImeCoordinateSpace::Dip => lease.dpr,
        ImeCoordinateSpace::Physical => 1.0,
    };
    let rel_x = (caret.x * scale).round();
    let rel_y = (caret.y * scale).round();
    let w = (caret.width * scale).round().max(1.0);
    let h = (caret.height * scale).round().max(1.0);
    if !(rel_x.is_finite() && rel_y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    let raw_x = i64::from(lease.slot_rect.x) + rel_x as i64;
    let raw_y = i64::from(lease.slot_rect.y) + rel_y as i64;
    let clip = lease.clip_rect;
    let clip_right = i64::from(clip.x) + i64::from(clip.width.max(1));
    let clip_bottom = i64::from(clip.y) + i64::from(clip.height.max(1));
    let clamped_x = raw_x.clamp(i64::from(clip.x), clip_right - 1) as i32;
    let clamped_y = raw_y.clamp(i64::from(clip.y), clip_bottom - 1) as i32;
    let clamped_w = (w as i64).clamp(1, (clip_right - i64::from(clamped_x)).max(1)) as i32;
    let clamped_h = (h as i64).clamp(1, (clip_bottom - i64::from(clamped_y)).max(1)) as i32;
    let candidate_y = (i64::from(clamped_y) + i64::from(clamped_h)).min(clip_bottom) as i32;
    Some(ImeCandidatePlacement {
        candidate_x: clamped_x,
        candidate_y,
        composition_x: clamped_x,
        composition_y: clamped_y,
        exclude_rect: IntRect {
            x: clamped_x,
            y: clamped_y,
            width: clamped_w,
            height: clamped_h,
        },
    })
}
