//! Reviewed, offline-only input resources. Every deployed byte is checked
//! against the compiled-in reviewed copy before private staging. No package
//! imports, live business.json, arbitrary logos/fonts or fallback directories.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Result, archive::FileDigest, files, require};

pub const RESOURCE_VERSION: &str = "invoice-kit-v2-draft-offline";
/// Versioned path schema only, NOT current resource bytes. Exact archive
/// verification must remain independent of today's installed templates/fonts.
pub(crate) const RESOURCE_NAMES_V1: &[&str; 8] = &[
    "common.typ",
    "invoice-a4.typ",
    "receipt-thermal.typ",
    "assets/logo.jpg",
    "fonts/FiraSans-Regular.ttf",
    "fonts/FiraSans-Bold.ttf",
    "fonts/FiraSans-Italic.ttf",
    "fonts/OFL.txt",
];
pub(crate) const RESOURCES: &[(&str, &[u8])] = &[
    (
        "common.typ",
        include_bytes!("../../invoice-resources/common.typ"),
    ),
    (
        "invoice-a4.typ",
        include_bytes!("../../invoice-resources/invoice-a4.typ"),
    ),
    (
        "receipt-thermal.typ",
        include_bytes!("../../invoice-resources/receipt-thermal.typ"),
    ),
    (
        "assets/logo.jpg",
        include_bytes!("../../invoice-resources/assets/logo.jpg"),
    ),
    (
        "fonts/FiraSans-Regular.ttf",
        include_bytes!("../../invoice-resources/fonts/FiraSans-Regular.ttf"),
    ),
    (
        "fonts/FiraSans-Bold.ttf",
        include_bytes!("../../invoice-resources/fonts/FiraSans-Bold.ttf"),
    ),
    (
        "fonts/FiraSans-Italic.ttf",
        include_bytes!("../../invoice-resources/fonts/FiraSans-Italic.ttf"),
    ),
    (
        "fonts/OFL.txt",
        include_bytes!("../../invoice-resources/fonts/OFL.txt"),
    ),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceManifest {
    pub schema_version: u32,
    pub resource_version: String,
    pub files: BTreeMap<String, FileDigest>,
}

#[derive(Clone, Debug)]
pub struct ControlledResources {
    pub(crate) manifest: ResourceManifest,
    pub(crate) bytes: BTreeMap<String, Vec<u8>>,
}

impl ControlledResources {
    /// Explicit deployed root, never discovered via PATH/current shop files.
    /// Missing resources produce an actionable error, never an image fallback.
    pub fn load(root: &Path) -> Result<Self> {
        files::absolute_directory(root).map_err(|_| "Invoice resources unavailable/unsafe: configure an absolute, reviewed invoice-resources directory (no links)")?;
        let mut bytes = BTreeMap::new();
        for (name, reviewed) in RESOURCES {
            let path = relative(root, name)?;
            let actual = files::read_deployment(&path, 1024 * 1024)
                .map_err(|_| "Invoice resource missing/unsafe: restore the reviewed offline template/font/logo bundle")?;
            require(
                actual == *reviewed,
                "Invoice resource hash mismatch: restore the reviewed offline bundle; do not render modified templates",
            )?;
            bytes.insert((*name).to_owned(), actual);
        }
        let manifest = ResourceManifest {
            schema_version: 1,
            resource_version: RESOURCE_VERSION.to_owned(),
            files: digests(&bytes),
        };
        Ok(Self { manifest, bytes })
    }
    pub fn manifest(&self) -> &ResourceManifest {
        &self.manifest
    }
    pub fn content_hash(&self) -> Result<String> {
        Ok(files::hash(&files::json(&self.manifest, 16 * 1024)?))
    }
}

pub(crate) fn digests(bytes: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, FileDigest> {
    bytes
        .iter()
        .map(|(name, data)| {
            (
                name.clone(),
                FileDigest {
                    sha256: files::hash(data),
                    bytes: data.len() as u64,
                },
            )
        })
        .collect()
}

pub(crate) fn relative(root: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    require(
        !name.is_empty()
            && name.len() <= 128
            && path.components().count() <= 3
            && path.components().all(|c| matches!(c, Component::Normal(_))),
        "unsafe rendered archive relative path",
    )?;
    let result = root.join(path);
    files::absolute_directory(result.parent().ok_or("resource path has no parent")?)?;
    Ok(result)
}
