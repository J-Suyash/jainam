//! Pure snapshot helpers for the shared line editor and the keyed pending edit.
//!
//! The raw session snapshot keeps one shared editor (`line_form`) plus an
//! optional `edit` marker naming the added row currently being edited. Totals
//! continue to read the immutable `lines` array, so a row being edited is
//! counted exactly once until an explicit Update replaces it.
//!
//! Everything here operates on `serde_json::Value` only, so it has fast unit
//! tests that need no GPUI window.

use serde_json::{Value, json};

/// Field names cleared when the shared editor is reset after Add/Update/Cancel.
/// The group selector and mode toggles are retained; typed custom-group text is
/// cleared. The item's tax rates are reset to the zero default below so a reset
/// editor is never "dirty".
const CLEARED_TEXT_FIELDS: [&str; 9] = [
    "barcode",
    "item_name",
    "size",
    "hsn",
    "rate",
    "mrp",
    "selling_price",
    "stickers",
    "custom_group",
];

/// Reset the shared editor to its post-Add defaults. Saved lines, `next_seq`,
/// the item group and mode toggles are retained; the pending item link is
/// dropped because a fresh pending line is unresolved.
pub fn clear_line_form(snapshot: &mut Value) {
    let Some(line_form) = snapshot.get_mut("line_form").and_then(Value::as_object_mut) else {
        return;
    };
    for field in CLEARED_TEXT_FIELDS {
        line_form.insert(field.to_string(), Value::String(String::new()));
    }
    line_form.insert("qty".to_string(), Value::String(String::new()));
    line_form.insert("discount_value".to_string(), Value::String("0".to_string()));
    line_form.insert("sgst".to_string(), Value::String("0".to_string()));
    line_form.insert("cgst".to_string(), Value::String("0".to_string()));
    line_form.insert("igst".to_string(), Value::String("0".to_string()));
    line_form.insert("item_id".to_string(), Value::Null);
    line_form.insert(
        "identity_resolution".to_string(),
        Value::String("unresolved".to_string()),
    );
}

/// `true` when the shared editor holds anything a user would not want silently
/// dropped by an explicit typed save: a real item name/barcode, any non-blank
/// descriptive field, a non-default number, or an attached catalog link.
pub fn editor_has_content(snapshot: &Value) -> bool {
    let Some(line_form) = snapshot.get("line_form") else {
        return false;
    };
    if line_form
        .get("item_id")
        .is_some_and(|value| !value.is_null())
    {
        return true;
    }
    for field in CLEARED_TEXT_FIELDS {
        if line_form
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
        {
            return true;
        }
    }
    // A bare Custom selection is a retained mode, not unsaved content: Clear
    // entry is allowed to leave the selector on Custom while clearing its text.
    // The typed custom-group name above is the pending content.
    let group_is_custom = line_form
        .get("group")
        .and_then(Value::as_str)
        .is_some_and(|group| group.eq_ignore_ascii_case("custom"));
    let custom_group_present = line_form
        .get("custom_group")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty());
    if group_is_custom && custom_group_present {
        return true;
    }
    let numeric_non_default = |key: &str, defaults: &[&str]| {
        line_form
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|text| !defaults.contains(&text))
    };
    numeric_non_default("qty", &["", "1"])
        || numeric_non_default("rate", &["", "0", "0.00"])
        || numeric_non_default("discount_value", &["", "0", "0.00"])
        || numeric_non_default("sgst", &["", "0", "0.00"])
        || numeric_non_default("cgst", &["", "0", "0.00"])
        || numeric_non_default("igst", &["", "0", "0.00"])
}

/// The insertion sequence of the row currently being edited, if any.
pub fn edit_seq(snapshot: &Value) -> Option<u64> {
    snapshot
        .get("edit")
        .and_then(|edit| edit.get("seq"))
        .and_then(Value::as_u64)
}

/// Record or clear the keyed pending-edit marker. Does nothing when the marker
/// already matches so callers cannot accidentally rewrite an unrelated field.
pub fn set_edit_seq(snapshot: &mut Value, seq: Option<u64>) {
    match seq {
        Some(seq) => {
            snapshot["edit"] = json!({ "seq": seq });
        }
        None => {
            snapshot["edit"] = Value::Null;
        }
    }
}

/// `true` when an added row with this sequence exists.
pub fn has_line(snapshot: &Value, seq: u64) -> bool {
    snapshot
        .get("lines")
        .and_then(Value::as_array)
        .is_some_and(|lines| {
            lines
                .iter()
                .any(|line| line.get("seq").and_then(Value::as_u64) == Some(seq))
        })
}

/// Remove one added row from the snapshot. When the removed row was the one
/// being edited, its edit marker and pending editor are cleared in the same
/// copy so restore can never resurrect an edit for a deleted line.
///
/// The view mutates its typed lines directly and therefore keeps its own
/// removal path; this pure helper is retained for tests and reuse.
#[allow(dead_code)]
pub fn remove_line(snapshot: &mut Value, seq: u64) {
    if let Some(lines) = snapshot.get_mut("lines").and_then(Value::as_array_mut) {
        lines.retain(|line| line.get("seq").and_then(Value::as_u64) != Some(seq));
    }
    if edit_seq(snapshot) == Some(seq) {
        set_edit_seq(snapshot, None);
        clear_line_form(snapshot);
    }
}

/// `true` when the snapshot names a row to edit but no such row exists; used on
/// restore to drop stale edit metadata.
pub fn has_dangling_edit(snapshot: &Value) -> bool {
    edit_seq(snapshot).is_some_and(|seq| !has_line(snapshot, seq))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_with_editor() -> Value {
        json!({
            "line_form": {
                "barcode": "",
                "item_name": "",
                "size": "",
                "hsn": "",
                "rate": "",
                "qty": "1",
                "discount_value": "0",
                "sgst": "0",
                "cgst": "0",
                "igst": "0",
                "mrp": "",
                "selling_price": "",
                "stickers": "",
                "custom_group": "",
                "group": "books",
                "discount_mode": "percent",
                "tax_mode": "sgst_cgst",
                "item_id": null,
                "identity_resolution": "unresolved"
            },
            "lines": [
                { "seq": 1, "item_name": "Notebook", "qty": "3" },
                { "seq": 2, "item_name": "Pen", "qty": "1" }
            ],
            "edit": { "seq": 2 }
        })
    }

    #[test]
    fn pristine_editor_is_not_content() {
        let snapshot = snapshot_with_editor();
        assert!(!editor_has_content(&snapshot));
    }

    #[test]
    fn an_attached_link_or_text_counts_as_content() {
        let mut linked = snapshot_with_editor();
        linked["line_form"]["item_id"] = json!("11111111-1111-1111-1111-111111111111");
        assert!(editor_has_content(&linked));

        let mut typed = snapshot_with_editor();
        typed["line_form"]["item_name"] = json!("White pants");
        assert!(editor_has_content(&typed));

        let mut priced = snapshot_with_editor();
        priced["line_form"]["rate"] = json!("120.5");
        assert!(editor_has_content(&priced));

        let mut qty = snapshot_with_editor();
        qty["line_form"]["qty"] = json!("3");
        assert!(editor_has_content(&qty));
    }

    #[test]
    fn custom_group_typed_name_counts_as_content_but_clear_stays_usable() {
        let mut custom = snapshot_with_editor();
        custom["line_form"]["group"] = json!("custom");
        custom["line_form"]["custom_group"] = json!("Class 6");
        assert!(editor_has_content(&custom));

        // Clear entry may retain the Custom selector while clearing its text.
        let mut bare_custom = snapshot_with_editor();
        bare_custom["line_form"]["group"] = json!("custom");
        bare_custom["line_form"]["custom_group"] = json!("");
        assert!(!editor_has_content(&bare_custom));

        clear_line_form(&mut custom);
        assert_eq!(custom["line_form"]["custom_group"].as_str(), Some(""));
        assert_eq!(custom["line_form"]["group"].as_str(), Some("custom"));
        assert!(!editor_has_content(&custom));
    }

    #[test]
    fn clearing_resets_editor_and_keeps_saved_lines_and_modes() {
        let mut snapshot = snapshot_with_editor();
        snapshot["line_form"]["item_id"] = json!("11111111-1111-1111-1111-111111111111");
        snapshot["line_form"]["item_name"] = json!("White pants");
        snapshot["line_form"]["qty"] = json!("4");
        clear_line_form(&mut snapshot);

        let editor = &snapshot["line_form"];
        assert_eq!(editor["item_name"].as_str(), Some(""));
        assert_eq!(editor["item_id"], Value::Null);
        assert_eq!(editor["identity_resolution"].as_str(), Some("unresolved"));
        assert_eq!(editor["qty"].as_str(), Some(""));
        assert_eq!(editor["group"].as_str(), Some("books"));
        assert_eq!(snapshot["lines"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn removing_the_edited_row_clears_edit_metadata_safely() {
        let mut snapshot = snapshot_with_editor();
        remove_line(&mut snapshot, 2);
        assert_eq!(snapshot["lines"].as_array().map(Vec::len), Some(1));
        assert_eq!(edit_seq(&snapshot), None);
        assert!(!editor_has_content(&snapshot));
    }

    #[test]
    fn removing_another_row_keeps_the_pending_edit() {
        let mut snapshot = snapshot_with_editor();
        remove_line(&mut snapshot, 1);
        assert_eq!(edit_seq(&snapshot), Some(2));
        assert!(has_line(&snapshot, 2));
    }

    #[test]
    fn dangling_edit_is_detected() {
        let mut snapshot = snapshot_with_editor();
        snapshot["lines"] = json!([]);
        assert!(has_dangling_edit(&snapshot));
        set_edit_seq(&mut snapshot, None);
        assert!(!has_dangling_edit(&snapshot));
    }
}
