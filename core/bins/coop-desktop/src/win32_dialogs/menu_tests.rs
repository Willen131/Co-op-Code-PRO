//! Unit tests for Win32 context menu normalization, coordinate floors, and safety limits.

use serde_json::{Value, json};

use super::model::{
    MAX_MENU_DEPTH, MAX_MENU_ITEMS, MenuEntry, normalize_items, resolve_client_point,
    resolve_selected_id,
};

#[test]
fn normalizes_headers_empty_children_separators_and_destructive_items() -> Result<(), String> {
    let items = vec![
        json!({"id": "h0", "label": "Section", "header": true, "separatorBefore": true}),
        json!({"id": "open", "label": "Open", "detail": "Ctrl+\tO\r\n", "separatorBefore": true}),
        json!({"id": "empty-sub", "label": "Empty", "children": []}),
        json!({"id": "header-sub", "label": "HdrOnly", "children": [{"id": "x", "label": "X", "header": true}]}),
        json!({"id": "rename", "label": "Rename", "separatorBefore": true}),
        json!({"id": "del1", "label": "Delete", "destructive": true}),
        json!({"id": "del2", "label": "Purge", "destructive": true}),
        json!({"id": "tail-h", "label": "Tail", "header": true, "separatorBefore": true}),
    ];
    let normalized = normalize_items(&items)?;
    assert_eq!(
        normalized,
        vec![
            MenuEntry::Item { id: json!("open"), label: "Open\tCtrl+ O".into(), disabled: false, checked: false },
            MenuEntry::Separator,
            MenuEntry::Item { id: json!("rename"), label: "Rename".into(), disabled: false, checked: false },
            MenuEntry::Separator,
            MenuEntry::Item { id: json!("del1"), label: "Delete".into(), disabled: false, checked: false },
            MenuEntry::Item { id: json!("del2"), label: "Purge".into(), disabled: false, checked: false },
        ]
    );
    Ok(())
}

#[test]
fn rejects_excessive_nesting_depth_and_item_counts() {
    let mut nested = json!({"id": "leaf", "label": "Leaf"});
    for level in 0..=(MAX_MENU_DEPTH + 2) {
        nested = json!({"id": format!("sub-{level}"), "label": "Sub", "children": [nested]});
    }
    assert!(normalize_items(&[nested]).is_err());

    let flood: Vec<Value> = (0..=MAX_MENU_ITEMS)
        .map(|i| json!({"id": format!("item-{i}"), "label": "Item"}))
        .collect();
    assert!(normalize_items(&flood).is_err());
}

#[test]
fn dpi_zero_and_invalid_zoom_fall_back_safely() {
    let pos = json!({"x": 100.0, "y": 50.0});
    assert_eq!(resolve_client_point(&pos, 0, 0.0, Some((0, 0, 800, 600))), Some((100, 50)));
    assert_eq!(resolve_client_point(&pos, 0, f64::NAN, Some((0, 0, 800, 600))), Some((100, 50)));
    assert_eq!(resolve_client_point(&pos, 144, 1.5, Some((0, 0, 800, 600))), Some((225, 113)));
    assert_eq!(resolve_client_point(&json!({"x": -10.0, "y": 10.0}), 96, 1.0, None), None);
    assert_eq!(resolve_client_point(&json!({"x": 900.0, "y": 10.0}), 96, 1.0, Some((0, 0, 800, 600))), None);
}

#[test]
fn resolve_selected_id_handles_zero_and_negative_without_underflow() {
    let ids = vec![json!("first"), json!("second")];
    assert_eq!(resolve_selected_id(0, &ids), Value::Null);
    assert_eq!(resolve_selected_id(-1, &ids), Value::Null);
    assert_eq!(resolve_selected_id(1, &ids), json!("first"));
    assert_eq!(resolve_selected_id(2, &ids), json!("second"));
    assert_eq!(resolve_selected_id(3, &ids), Value::Null);
}
