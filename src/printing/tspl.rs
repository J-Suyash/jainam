//! Pure TSPL (TSC) command renderer.
//!
//! Only the commands present in the read-only reference template are emitted:
//! `SIZE`, `GAP`, `DIRECTION`, `REFERENCE`, `OFFSET`, `SET PEEL/CUTTER/TEAR`,
//! `CODEPAGE`, `CLS`, `TEXT`, `BARCODE`, `BOX` and `PRINT`. No device is opened
//! and no network call is made here.
//!
//! Every dynamic value is embedded inside a double-quoted command argument.
//! A value is written only after the same printable-ASCII/no-quote check the
//! batch builder applies, so CR, LF, NUL, non-ASCII and `"` can never break out
//! of the quoted argument. Values are never dropped or substituted.

use super::model::{LabelGeometry, LabelIssue, PreparedLabel, format_mm, is_print_safe};

/// One label plus the effective horizontal name multiplier chosen by the batch
/// builder (which may be lower than the configured one to avoid overflow).
pub struct RenderLabel<'a> {
    pub label: &'a PreparedLabel,
    pub name_x_multiplier: u32,
}

/// Render a complete TSPL byte stream: one static setup header, then a
/// `CLS`/content/`PRINT 1,copies` block per row. The returned bytes are exactly
/// what would be submitted; nothing here sends them.
///
/// Re-validates each dynamic value defensively even though `build_label_job`
/// already did, so a direct caller cannot inject command bytes.
pub fn build_tspl(
    geometry: &LabelGeometry,
    labels: &[RenderLabel<'_>],
) -> Result<Vec<u8>, Vec<LabelIssue>> {
    let mut issues = Vec::new();
    for render in labels {
        let seq = Some(render.label.seq);
        if !is_print_safe(&render.label.printed_name) {
            issues.push(issue(seq, "Item name"));
        }
        if !is_print_safe(&render.label.barcode) {
            issues.push(issue(seq, "Barcode"));
        }
        if !render.label.size.is_empty() && !is_print_safe(&render.label.size) {
            issues.push(issue(seq, "Size"));
        }
        if let Some(price) = &render.label.price {
            if !is_print_safe(price) {
                issues.push(issue(seq, "Price"));
            }
        }
        if let Some(date) = &render.label.date {
            if !is_print_safe(date) {
                issues.push(issue(seq, "Date"));
            }
        }
    }
    if !issues.is_empty() {
        return Err(issues);
    }

    let mut out = String::new();
    write_header(&mut out, geometry);
    for render in labels {
        out.push_str("CLS\n");
        write_label(&mut out, geometry, render);
        out.push_str(&format!("PRINT 1,{}\n", render.label.copies));
    }
    Ok(out.into_bytes())
}

fn issue(seq: Option<u64>, field: &'static str) -> LabelIssue {
    LabelIssue {
        seq,
        field,
        message: format!(
            "{field} contains characters that cannot be printed safely (printable ASCII without '\"' required)"
        ),
    }
}

fn write_header(out: &mut String, geometry: &LabelGeometry) {
    out.push_str(&format!(
        "SIZE {} mm,{} mm\n",
        format_mm(geometry.label_width_mm),
        format_mm(geometry.label_height_mm)
    ));
    out.push_str(&format!("GAP {} mm,0 mm\n", format_mm(geometry.gap_mm)));
    out.push_str(&format!("DIRECTION {}\n", geometry.direction));
    out.push_str(&format!(
        "REFERENCE {},{}\n",
        geometry.reference_x, geometry.reference_y
    ));
    out.push_str(&format!("OFFSET {} mm\n", format_mm(geometry.offset_mm)));
    out.push_str("SET PEEL OFF\n");
    out.push_str("SET CUTTER OFF\n");
    out.push_str("SET TEAR ON\n");
    out.push_str("CODEPAGE 1252\n");
}

fn write_label(out: &mut String, geometry: &LabelGeometry, render: &RenderLabel<'_>) {
    let label = render.label;

    if geometry.name.visible {
        write_text(
            out,
            &geometry.name,
            render.name_x_multiplier,
            &label.printed_name,
        );
    }
    if geometry.price.visible {
        if let Some(price) = &label.price {
            write_text(out, &geometry.price, geometry.price.x_multiplier, price);
        }
    }
    if geometry.barcode.visible {
        let barcode = &geometry.barcode;
        let readable = u8::from(barcode.readable);
        out.push_str(&format!(
            "BARCODE {},{},\"{}\",{},{},{},{},{},\"{}\"\n",
            barcode.x,
            barcode.y,
            barcode.code_type,
            barcode.height,
            readable,
            barcode.rotation,
            barcode.narrow,
            barcode.wide,
            label.barcode
        ));
    }
    if geometry.code_text.visible {
        write_text(
            out,
            &geometry.code_text,
            geometry.code_text.x_multiplier,
            &label.barcode,
        );
    }
    if geometry.date.visible {
        if let Some(date) = &label.date {
            write_text(out, &geometry.date, geometry.date.x_multiplier, date);
        }
    }
    if geometry.size_box.visible && !label.size.is_empty() {
        let size_box = &geometry.size_box;
        out.push_str(&format!(
            "BOX {},{},{},{},{}\n",
            size_box.x1, size_box.y1, size_box.x2, size_box.y2, size_box.thickness
        ));
        if geometry.size_text.visible {
            write_text(
                out,
                &geometry.size_text,
                geometry.size_text.x_multiplier,
                &label.size,
            );
        }
    }
}

fn write_text(
    out: &mut String,
    element: &super::model::TextGeometry,
    x_multiplier: u32,
    value: &str,
) {
    out.push_str(&format!(
        "TEXT {},{},\"{}\",{},{},{},\"{}\"\n",
        element.x,
        element.y,
        element.font,
        element.rotation,
        x_multiplier,
        element.y_multiplier,
        value
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printing::model::{
        StickerBatchInput, StickerLayout, StickerLineSnapshot, StickerSettings, build_label_job,
    };

    fn row(seq: u64, name: &str, barcode: &str, copies: u32) -> StickerLineSnapshot {
        StickerLineSnapshot {
            seq,
            item_name: name.to_string(),
            group: "Shirts".to_string(),
            custom_group: String::new(),
            barcode: barcode.to_string(),
            selling_price: "100".to_string(),
            mrp: "120".to_string(),
            bill_date: "01/01/2026".to_string(),
            stickers: Some(copies),
        }
    }

    fn build(rows: Vec<StickerLineSnapshot>) -> Vec<u8> {
        build_label_job(
            &StickerSettings::default(),
            &StickerBatchInput {
                lines: rows,
                copies_override: None,
                today_date: None,
            },
        )
        .unwrap()
        .tspl
    }

    #[test]
    fn header_and_single_row_batching() {
        let bytes = build(vec![row(1, "SHIRT", "B0001", 3)]);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("SIZE 50 mm,25 mm\nGAP 3 mm,0 mm\n"));
        assert!(text.contains("DIRECTION 1\nREFERENCE 0,0\nOFFSET 0 mm\n"));
        assert!(text.contains("SET PEEL OFF\nSET CUTTER OFF\nSET TEAR ON\nCODEPAGE 1252\n"));
        assert_eq!(text.matches("CLS\n").count(), 1);
        assert_eq!(text.matches("PRINT 1,3\n").count(), 1);
        assert!(text.contains("BARCODE 18,54,\"128\",62,0,0,2,4,\"B0001\""));
        assert!(text.contains("\"SHIRT\""));
        assert!(text.contains("\"Rs.100\""));
        assert!(text.contains("\"01/01/2026\""));
    }

    #[test]
    fn each_row_gets_its_own_print_block() {
        let bytes = build(vec![
            row(1, "SHIRT", "B0001", 2),
            row(2, "PANT", "B0002", 1),
        ]);
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text.matches("CLS\n").count(), 2);
        assert!(text.contains("PRINT 1,2\n"));
        assert!(text.contains("PRINT 1,1\n"));
        assert!(text.contains("\"B0001\""));
        assert!(text.contains("\"B0002\""));
    }

    #[test]
    fn injection_attempts_are_rejected_before_any_bytes() {
        let geometry = StickerLayout::default().geometry().unwrap();
        let label = PreparedLabel {
            seq: 9,
            item_name: "BAD".to_string(),
            printed_name: "BAD\nCLS".to_string(),
            size: String::new(),
            barcode: "OK".to_string(),
            price: None,
            date: None,
            copies: 1,
        };
        let result = build_tspl(
            &geometry,
            &[RenderLabel {
                label: &label,
                name_x_multiplier: 1,
            }],
        );
        assert!(result.is_err());
        let issues = result.unwrap_err();
        assert_eq!(issues[0].seq, Some(9));
        assert_eq!(issues[0].field, "Item name");
    }

    #[test]
    fn quote_and_non_ascii_barcode_are_rejected() {
        let geometry = StickerLayout::default().geometry().unwrap();
        for bad in ["A\"B", "A\u{e9}"] {
            let label = PreparedLabel {
                seq: 1,
                item_name: "X".to_string(),
                printed_name: "X".to_string(),
                size: String::new(),
                barcode: bad.to_string(),
                price: None,
                date: None,
                copies: 1,
            };
            assert!(
                build_tspl(
                    &geometry,
                    &[RenderLabel {
                        label: &label,
                        name_x_multiplier: 1,
                    }],
                )
                .is_err(),
                "barcode {bad:?}"
            );
        }
    }

    #[test]
    fn empty_size_omits_the_size_box() {
        let bytes = build(vec![row(1, "SHIRT", "B0001", 1)]);
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("BOX "));
    }
}
