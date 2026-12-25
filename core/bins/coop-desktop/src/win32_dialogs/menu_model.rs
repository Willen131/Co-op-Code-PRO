//! @layer L4
//! @purpose Pure context-menu item normalization, depth/count limits, and client coordinate scaling.
//! @invariants Depth <= 8, total items <= 256, zero leading/trailing/duplicate separators, safe DPI/zoom floors.
//! @public-surface MenuEntry, MAX_MENU_DEPTH, MAX_MENU_ITEMS, normalize_items, resolve_client_point, resolve_selected_id

use serde_json::Value;

pub(super) const MAX_MENU_DEPTH: usize = 8;
pub(super) const MAX_MENU_ITEMS: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum MenuEntry {
    Separator,
    Item {
        id: Value,
        label: String,
        disabled: bool,
        checked: bool,
    },
    Submenu {
        label: String,
        disabled: bool,
        children: Vec<MenuEntry>,
    },
}

fn format_label(item: &Value) -> Result<String, String> {
    let mut label = item["label"].as_str().ok_or("Missing menu label")?.to_owned();
    if let Some(detail) = item["detail"].as_str() {
        let clean: String = detail
            .chars()
            .map(|ch| if matches!(ch, '\t' | '\r' | '\n') { ' ' } else { ch })
            .collect();
        let trimmed = clean.trim();
        if !trimmed.is_empty() {
            label.push('\t');
            label.push_str(trimmed);
        }
    }
    Ok(label)
}

pub(super) fn normalize_items(items: &[Value]) -> Result<Vec<MenuEntry>, String> {
    let mut total = 0usize;
    normalize_level(items, 0, &mut total)
}

fn normalize_level(
    items: &[Value],
    depth: usize,
    total: &mut usize,
) -> Result<Vec<MenuEntry>, String> {
    if depth > MAX_MENU_DEPTH {
        return Err("Context menu nesting depth limit exceeded".into());
    }
    let mut out = Vec::new();
    let mut has_visible = false;
    let mut carry_sep = false;
    let mut destructive_sep_added = false;
    for item in items {
        let explicit_sep = item["separatorBefore"] == true;
        if item["header"] == true {
            carry_sep |= explicit_sep;
            continue;
        }
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            if children.is_empty() {
                carry_sep |= explicit_sep;
                continue;
            }
            let sub = normalize_level(children, depth + 1, total)?;
            if sub.is_empty() {
                carry_sep |= explicit_sep;
                continue;
            }
            *total = total.saturating_add(1);
            if *total > MAX_MENU_ITEMS {
                return Err("Context menu item limit exceeded".into());
            }
            let label = format_label(item)?;
            if has_visible && (explicit_sep || carry_sep) {
                out.push(MenuEntry::Separator);
            }
            out.push(MenuEntry::Submenu {
                label,
                disabled: item["disabled"] == true,
                children: sub,
            });
            has_visible = true;
            carry_sep = false;
            continue;
        }
        *total = total.saturating_add(1);
        if *total > MAX_MENU_ITEMS {
            return Err("Context menu item limit exceeded".into());
        }
        let label = format_label(item)?;
        let destructive = item["destructive"] == true;
        let need_sep = explicit_sep || carry_sep || (destructive && !destructive_sep_added);
        if has_visible && need_sep {
            out.push(MenuEntry::Separator);
        }
        if destructive {
            destructive_sep_added = true;
        }
        out.push(MenuEntry::Item {
            id: item["id"].clone(),
            label,
            disabled: item["disabled"] == true,
            checked: item["checked"] == true,
        });
        has_visible = true;
        carry_sep = false;
    }
    Ok(out)
}

pub fn resolve_client_point(
    pos: &Value,
    dpi: u32,
    raw_zoom: f64,
    client_rect: Option<(i32, i32, i32, i32)>,
) -> Option<(i32, i32)> {
    let x = pos["x"].as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
    let y = pos["y"].as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
    let eff_dpi = if dpi == 0 { 96 } else { dpi };
    let eff_zoom = if raw_zoom.is_finite() && raw_zoom > 0.0 { raw_zoom } else { 1.0 };
    let scale = f64::from(eff_dpi) / 96.0 * eff_zoom;
    let px = (x * scale).round();
    let py = (y * scale).round();
    if !px.is_finite() || !py.is_finite() || px < 0.0 || py < 0.0 || px > f64::from(i32::MAX) || py > f64::from(i32::MAX) {
        return None;
    }
    let (cx, cy) = (px as i32, py as i32);
    if let Some((l, t, r, b)) = client_rect
        && (cx < l || cx > r || cy < t || cy > b)
    {
        return None;
    }
    Some((cx, cy))
}

pub(super) fn resolve_selected_id(selected: i32, ids: &[Value]) -> Value {
    if selected <= 0 {
        return Value::Null;
    }
    usize::try_from(selected - 1)
        .ok()
        .and_then(|idx| ids.get(idx))
        .cloned()
        .unwrap_or(Value::Null)
}
