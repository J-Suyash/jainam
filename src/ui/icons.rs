//! Small, embedded stroke icons for the portable desktop build.
use gpui::{AssetSource, Rgba, SharedString, Svg, prelude::*, px, svg};
use std::borrow::Cow;

pub struct Icons;

const PATHS: &[(&str, &str)] = &[
    (
        "book",
        "M2 5q5-2 10 2 5-4 10-2v14q-5-2-10 2-5-4-10-2ZM12 7v14M6 2l6 3 6-3",
    ),
    (
        "purchase",
        "M3 9v11h18V9M3 14h5l2 3h4l2-3h5M12 2v10m-4-4 4 4 4-4",
    ),
    (
        "sale",
        "M2 4h3l3 11h11l3-8H6M8 19a1 1 0 1 0 2 0 1 1 0 1 0-2 0M17 19a1 1 0 1 0 2 0 1 1 0 1 0-2 0",
    ),
    ("send", "M4 13v7h16v-7M12 15V3M7 8l5-5 5 5"),
    ("return", "M9 4 3 10l6 6M3 10h12a6 6 0 0 1 0 12h-2"),
    ("credit", "M3 5h18v14H3ZM3 10h18M7 15h4"),
    ("history", "M3 4v6h6M3 10a9 9 0 1 1 1 7M12 7v6l4 2"),
    ("ledger", "M5 3h15v18H5ZM9 3v18M13 8h4m-4 4h4"),
    (
        "stock",
        "M12 2 2 7v10l10 5 10-5V7ZM2 7l10 5 10-5M12 12v10M7 4.5l10 5",
    ),
    (
        "search",
        "M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0ZM16 16l6 6",
    ),
    ("menu", "M3 5h18M3 12h18M3 19h18"),
    (
        "barcode",
        "M3 8V4h4m10 0h4v4M3 16v4h4m10 0h4v-4M6 8v8m4-8v8m3-8v8m5-8v8",
    ),
    ("bill", "M5 2h14v20l-3-2-4 2-4-2-3 2ZM9 7h6M9 11h6M9 15h4"),
    (
        "adjust",
        "M3 7h5m4 0h9M3 17h9m4 0h5M8 5h4v4H8Zm4 10h4v4h-4Z",
    ),
];

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(PATHS.iter().find(|(name, _)| *name == path).map(|(_, d)| {
            Cow::Owned(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.8" d="{d}"/></svg>"#).into_bytes())
        }))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(PATHS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

pub fn icon(name: &'static str, size: f32, color: Rgba) -> Svg {
    svg()
        .path(name)
        .size(px(size))
        .flex_none()
        .text_color(color)
}
