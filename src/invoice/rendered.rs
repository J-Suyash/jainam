//! Separate immutable rendered-SAMPLE archives. A ready record contains BOTH
//! structurally verified PDF and PNG pages; prepared JSON is never sufficient.
//! Exact reprint reads the retained reference and archived bytes only. No current
//! adapter, settings validation, resource installation or compiler is consulted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Result,
    archive::{ArchiveNamespace, FileDigest, RecoveryEntry, RecoveryState},
    files,
    output::{self, PixelSize},
    platform,
    renderer::{MAX_BUNDLE_BYTES, MAX_PDF_BYTES, MAX_PNG_BYTES, RenderBinding, safe_name},
    requests::{RequestKey, RequestTicket},
    require, resources,
};

const MANIFEST_LIMIT: usize = 64 * 1024;
const MAX_RECORDS: usize = 1024;
const MAX_PENDING: usize = 64;
const RECOVERY_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderedManifest {
    schema_version: u32,
    archive_id: String,
    binding: RenderBinding,
    pages: Vec<PixelSize>,
    files: BTreeMap<String, FileDigest>,
}
impl RenderedManifest {
    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }
    pub fn binding(&self) -> &RenderBinding {
        &self.binding
    }
    pub fn pages(&self) -> &[PixelSize] {
        &self.pages
    }
    pub fn files(&self) -> &BTreeMap<String, FileDigest> {
        &self.files
    }
    pub fn is_sample(&self) -> bool {
        true
    }
    pub fn is_draft(&self) -> bool {
        self.binding.source().is_draft()
    }
    fn validate(&self) -> Result<()> {
        self.binding.validate()?;
        require(
            self.schema_version == 1 && self.archive_id == self.binding.content_hash()?,
            "rendered manifest identity mismatch",
        )?;
        require(
            !self.pages.is_empty() && self.pages.len() <= 16,
            "rendered page count exceeds limit",
        )?;
        let mut pixels = 0_u64;
        for page in &self.pages {
            require(
                page.width > 0 && page.height > 0 && page.width <= 4096 && page.height <= 8192,
                "rendered page dimensions exceed limit",
            )?;
            pixels += u64::from(page.width) * u64::from(page.height);
        }
        require(
            pixels <= 24_000_000,
            "rendered aggregate pixels exceed limit",
        )?;
        let names: BTreeSet<_> = self
            .binding
            .inputs
            .keys()
            .cloned()
            .chain([
                "invoice.pdf".into(),
                "render-binding.json".into(),
                "resource-manifest.json".into(),
            ])
            .chain((1..=self.pages.len()).map(|p| format!("page-{p}.png")))
            .chain(["version", "pdf", "png"].into_iter().flat_map(|phase| {
                ["stdout", "stderr"].map(move |stream| format!("{phase}.{stream}"))
            }))
            .collect();
        require(
            self.files.keys().cloned().collect::<BTreeSet<_>>() == names,
            "rendered manifest missing or unapproved files",
        )?;
        let mut total = 0_u64;
        let mut output_bytes = 0_u64;
        for (name, digest) in &self.files {
            safe_name(name)?;
            let limit = match name.as_str() {
                "render-binding.json" => 32 * 1024,
                "resource-manifest.json" => 16 * 1024,
                name if name.ends_with(".stdout") || name.ends_with(".stderr") => 64 * 1024,
                _ => MAX_PDF_BYTES,
            };
            require(
                files::valid_hash(&digest.sha256) && digest.bytes <= limit as u64,
                "invalid rendered file metadata",
            )?;
            total += digest.bytes;
            if name == "invoice.pdf"
                || name.ends_with(".png")
                || name.ends_with(".stdout")
                || name.ends_with(".stderr")
            {
                output_bytes += digest.bytes;
            }
        }
        require(
            total <= MAX_BUNDLE_BYTES as u64
                && output_bytes <= super::renderer::MAX_OUTPUT_BYTES as u64,
            "rendered archive exceeds byte budget",
        )?;
        for (name, digest) in &self.binding.inputs {
            require(
                self.files.get(name) == Some(digest),
                "rendered frozen input digest mismatch",
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderedReference {
    namespace: ArchiveNamespace,
    archive_id: String,
    manifest_sha256: String,
}
impl RenderedReference {
    pub fn namespace(&self) -> ArchiveNamespace {
        self.namespace
    }
    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }
    pub fn manifest_hash(&self) -> &str {
        &self.manifest_sha256
    }
    pub fn validate(&self) -> Result<()> {
        ArchiveNamespace::new(self.namespace.id())?;
        require(
            files::valid_hash(&self.archive_id) && files::valid_hash(&self.manifest_sha256),
            "invalid explicit rendered archive reference",
        )
    }
}
fn reference(manifest: &RenderedManifest, bytes: &[u8]) -> RenderedReference {
    RenderedReference {
        namespace: manifest.binding.source().namespace(),
        archive_id: manifest.archive_id.clone(),
        manifest_sha256: files::hash(bytes),
    }
}

#[derive(Debug)]
pub struct RenderedSample {
    manifest: RenderedManifest,
    manifest_bytes: Vec<u8>,
    files: BTreeMap<String, Vec<u8>>,
}
impl RenderedSample {
    pub(crate) fn from_verified(
        binding: RenderBinding,
        pages: Vec<PixelSize>,
        files: BTreeMap<String, Vec<u8>>,
    ) -> Result<Self> {
        let manifest = RenderedManifest {
            schema_version: 1,
            archive_id: binding.content_hash()?,
            binding,
            pages,
            files: resources::digests(&files),
        };
        manifest.validate()?;
        validate_outputs(&manifest, &files)?;
        let manifest_bytes = files::json(&manifest, MANIFEST_LIMIT)?;
        Ok(Self {
            manifest,
            manifest_bytes,
            files,
        })
    }
    pub fn manifest(&self) -> &RenderedManifest {
        &self.manifest
    }
    pub fn reference(&self) -> RenderedReference {
        reference(&self.manifest, &self.manifest_bytes)
    }
    pub fn pdf_bytes(&self) -> &[u8] {
        &self.files["invoice.pdf"]
    }
    pub fn preview_pages(&self) -> impl ExactSizeIterator<Item = PreviewPage<'_>> {
        preview_pages(&self.manifest, &self.files)
    }
}

/// Borrowed encoded PNG with verified dimensions/digest. A future GPUI image
/// cache can consume these buffers without trusting mutable work/output paths.
#[derive(Clone, Copy, Debug)]
pub struct PreviewPage<'a> {
    pub number: usize,
    pub width: u32,
    pub height: u32,
    pub png_bytes: &'a [u8],
    pub sha256: &'a str,
}
fn preview_pages<'a>(
    manifest: &'a RenderedManifest,
    files: &'a BTreeMap<String, Vec<u8>>,
) -> impl ExactSizeIterator<Item = PreviewPage<'a>> {
    manifest.pages.iter().enumerate().map(|(index, page)| {
        let name = format!("page-{}.png", index + 1);
        PreviewPage {
            number: index + 1,
            width: page.width,
            height: page.height,
            png_bytes: &files[&name],
            sha256: &manifest.files[&name].sha256,
        }
    })
}

#[derive(Debug)]
pub struct VerifiedRenderedArchive {
    reference: RenderedReference,
    manifest: RenderedManifest,
    files: BTreeMap<String, Vec<u8>>,
}
impl VerifiedRenderedArchive {
    pub fn reference(&self) -> &RenderedReference {
        &self.reference
    }
    pub fn manifest(&self) -> &RenderedManifest {
        &self.manifest
    }
    pub fn pdf_bytes(&self) -> &[u8] {
        &self.files["invoice.pdf"]
    }
    pub fn preview_pages(&self) -> impl ExactSizeIterator<Item = PreviewPage<'_>> {
        preview_pages(&self.manifest, &self.files)
    }
    pub fn file_bytes(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }
    pub fn request_key(&self) -> Result<RequestKey> {
        RequestKey::for_render(&self.manifest.binding)
    }
}

fn validate_outputs(manifest: &RenderedManifest, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    require(
        files::decode::<RenderBinding>(&files["render-binding.json"])? == manifest.binding
            && files::decode::<resources::ResourceManifest>(&files["resource-manifest.json"])?
                == *manifest.binding.resource_manifest(),
        "archived render/resource binding mismatch",
    )?;
    let invoice: serde_json::Value = files::decode(&files["invoice.json"])?;
    let draft = manifest.binding.source().is_draft();
    let field = |name: &str| {
        invoice
            .get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    require(
        invoice.get("sample") == Some(&serde_json::Value::Bool(true))
            && invoice
                .get("draft")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
                == draft
            && field("copy-label")
                == if draft {
                    "DRAFT — SAMPLE — NOT FOR ISSUE"
                } else {
                    "SAMPLE — NOT FOR ISSUE"
                }
            && field("note").contains("NOT FOR ISSUE"),
        "archived invoice lost mandatory sample/draft labels",
    )?;
    if draft {
        require(
            field("paid").is_empty()
                && field("balance").is_empty()
                && invoice
                    .get("payments")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty)
                && field("note").contains("Settlement is pending"),
            "draft archive asserts settlement or lacks pending disclosure",
        )?;
    } else {
        require(
            !field("paid").is_empty() && !field("balance").is_empty(),
            "completed archive lost frozen settlement values",
        )?;
    }
    require(
        manifest
            .binding
            .compiler()
            .matches_version(&files["version.stdout"]),
        "archived compiler version differs from binding",
    )?;
    for name in [
        "version.stderr",
        "pdf.stdout",
        "pdf.stderr",
        "png.stdout",
        "png.stderr",
    ] {
        require(
            files[name].is_empty(),
            "archived compiler diagnostics require review",
        )?;
    }
    let geometry = output::pdf(&files["invoice.pdf"], manifest.binding.ppi())?;
    require(
        geometry.len() == manifest.pages.len(),
        "archived PDF/preview page counts differ",
    )?;
    for (index, expected) in geometry.into_iter().enumerate() {
        let bytes = &files[&format!("page-{}.png", index + 1)];
        require(bytes.len() <= MAX_PNG_BYTES, "archived PNG exceeds limit")?;
        require(
            output::png(bytes, expected)? == manifest.pages[index],
            "archived PNG dimensions differ from manifest",
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamespaceRecord {
    schema_version: u32,
    kind: String,
    namespace: ArchiveNamespace,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingRecord {
    schema_version: u32,
    namespace: ArchiveNamespace,
    archive_id: String,
}

#[derive(Clone, Debug)]
pub struct RenderedStore {
    root: PathBuf,
    namespace: ArchiveNamespace,
}
#[derive(Debug)]
pub struct StagedRenderedPublication {
    directory: PathBuf,
    reference: RenderedReference,
    binding: RenderBinding,
}
#[derive(Debug)]
pub struct RenderedPublication {
    pub archive: VerifiedRenderedArchive,
    pub newly_published: bool,
}
impl RenderedStore {
    pub fn create(root: &Path, namespace: ArchiveNamespace) -> Result<Self> {
        ArchiveNamespace::new(namespace.id())?;
        files::create_private_directory(root)?;
        files::write_new(
            &root.join("namespace.json"),
            &files::json(
                &NamespaceRecord {
                    schema_version: 1,
                    kind: "rendered-samples-v1".into(),
                    namespace,
                },
                1024,
            )?,
        )?;
        for name in ["ready", "pending"] {
            files::create_private_directory(&root.join(name))?;
        }
        Self::open(root, namespace)
    }
    pub fn open(root: &Path, namespace: ArchiveNamespace) -> Result<Self> {
        let store = Self {
            root: root.to_path_buf(),
            namespace,
        };
        store.check()?;
        Ok(store)
    }
    fn check(&self) -> Result<()> {
        files::private_directory(&self.root)?;
        ArchiveNamespace::new(self.namespace.id())?;
        require(
            files::names(&self.root, 3)?
                == ["namespace.json".into(), "pending".into(), "ready".into()].into(),
            "unexpected rendered store contents",
        )?;
        let record: NamespaceRecord =
            files::decode(&files::read(&self.root.join("namespace.json"), 1024)?)?;
        require(
            record.schema_version == 1
                && record.kind == "rendered-samples-v1"
                && record.namespace == self.namespace,
            "rendered store namespace mismatch",
        )?;
        files::private_directory(&self.root.join("ready"))?;
        files::private_directory(&self.root.join("pending"))
    }
    pub fn publish(
        &self,
        rendered: &RenderedSample,
        ticket: &RequestTicket,
    ) -> Result<RenderedPublication> {
        self.check()?;
        self.check_ticket(&rendered.manifest.binding, ticket)?;
        let expected = rendered.reference();
        match std::fs::symlink_metadata(self.root.join("ready").join(expected.archive_id())) {
            Ok(_) => {
                let archive = self.verify(&expected)?;
                self.check_ticket(&rendered.manifest.binding, ticket)?;
                return Ok(RenderedPublication {
                    archive,
                    newly_published: false,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.publish_staged(self.stage(rendered, ticket)?, ticket)
    }
    pub fn stage(
        &self,
        rendered: &RenderedSample,
        ticket: &RequestTicket,
    ) -> Result<StagedRenderedPublication> {
        self.check()?;
        self.check_ticket(&rendered.manifest.binding, ticket)?;
        rendered.manifest.validate()?;
        require(
            rendered.reference().namespace == self.namespace,
            "rendered sample namespace mismatch",
        )?;
        require(
            files::names(&self.root.join("ready"), MAX_RECORDS)?.len() < MAX_RECORDS
                && files::names(&self.root.join("pending"), MAX_PENDING)?.len() < MAX_PENDING,
            "rendered archive count budget exhausted; review recovery",
        )?;
        let directory = self.root.join("pending").join(Uuid::new_v4().to_string());
        files::create_private_directory(&directory)?;
        for name in ["assets", "fonts"] {
            files::create_private_directory(&directory.join(name))?;
        }
        let reference = rendered.reference();
        files::write_new(
            &directory.join("pending.json"),
            &files::json(
                &PendingRecord {
                    schema_version: 1,
                    namespace: self.namespace,
                    archive_id: reference.archive_id.clone(),
                },
                1024,
            )?,
        )?;
        for (name, bytes) in &rendered.files {
            self.check_ticket(&rendered.manifest.binding, ticket)?;
            files::write_new(&resources::relative(&directory, name)?, bytes)?;
        }
        files::write_new(&directory.join("manifest.json"), &rendered.manifest_bytes)?;
        for name in rendered
            .files
            .keys()
            .map(String::as_str)
            .chain(["manifest.json", "pending.json"])
        {
            platform::seal_file(&resources::relative(&directory, name)?, false)?;
        }
        // Moving a directory between parents may require write access to its
        // own `..` entry. Seal the root only AFTER the no-replace move; all
        // payload files and resource directories are already read-only.
        for name in ["assets", "fonts"] {
            platform::seal_directory(&directory.join(name))?;
        }
        let mut budget = MAX_BUNDLE_BYTES + MANIFEST_LIMIT + 1024;
        self.verify_at(&directory, &reference, &mut budget)?;
        self.check_ticket(&rendered.manifest.binding, ticket)?;
        Ok(StagedRenderedPublication {
            directory,
            reference,
            binding: rendered.manifest.binding.clone(),
        })
    }
    pub fn publish_staged(
        &self,
        staged: StagedRenderedPublication,
        ticket: &RequestTicket,
    ) -> Result<RenderedPublication> {
        self.check()?;
        self.check_ticket(&staged.binding, ticket)?;
        require(
            staged.directory.parent() == Some(self.root.join("pending").as_path())
                && staged.reference.namespace == self.namespace,
            "rendered staged store mismatch",
        )?;
        let mut budget = MAX_BUNDLE_BYTES + MANIFEST_LIMIT + 1024;
        self.verify_at(&staged.directory, &staged.reference, &mut budget)?;
        self.check_ticket(&staged.binding, ticket)?;
        let newly_published = files::publish(
            &staged.directory,
            &self.root.join("ready").join(staged.reference.archive_id()),
        )?;
        if newly_published {
            platform::seal_directory(&self.root.join("ready").join(staged.reference.archive_id()))?;
            files::sync_directory(&self.root.join("ready").join(staged.reference.archive_id()))?;
        }
        let archive = self.verify(&staged.reference)?;
        self.check_ticket(&staged.binding, ticket)?;
        Ok(RenderedPublication {
            archive,
            newly_published,
        })
    }
    pub fn verify(&self, expected: &RenderedReference) -> Result<VerifiedRenderedArchive> {
        self.check()?;
        expected.validate()?;
        require(
            expected.namespace == self.namespace,
            "explicit rendered reprint namespace mismatch",
        )?;
        let directory = self.root.join("ready").join(expected.archive_id());
        platform::require_sealed(&directory, true)?;
        let mut budget = MAX_BUNDLE_BYTES + MANIFEST_LIMIT + 1024;
        self.verify_at(&directory, expected, &mut budget)
    }
    fn check_ticket(&self, binding: &RenderBinding, ticket: &RequestTicket) -> Result<()> {
        ticket.check()?;
        require(
            *ticket.key() == RequestKey::for_render(binding)?
                && binding.source().namespace() == self.namespace,
            "render publication request/stage/namespace mismatch",
        )
    }
    fn verify_at(
        &self,
        directory: &Path,
        expected: &RenderedReference,
        budget: &mut usize,
    ) -> Result<VerifiedRenderedArchive> {
        files::private_directory(directory)?;
        platform::require_sealed(&directory.join("manifest.json"), false)?;
        let bytes = consume(&directory.join("manifest.json"), MANIFEST_LIMIT, budget)?;
        require(
            files::hash(&bytes) == expected.manifest_sha256,
            "rendered manifest hash mismatch",
        )?;
        let manifest: RenderedManifest = files::decode(&bytes)?;
        manifest.validate()?;
        require(
            reference(&manifest, &bytes) == *expected && expected.namespace == self.namespace,
            "rendered reference identity mismatch",
        )?;
        let marker: PendingRecord =
            files::decode(&consume(&directory.join("pending.json"), 1024, budget)?)?;
        platform::require_sealed(&directory.join("pending.json"), false)?;
        require(
            marker.schema_version == 1
                && marker.namespace == self.namespace
                && marker.archive_id == expected.archive_id,
            "rendered publication marker mismatch",
        )?;
        let mut expected_names: BTreeSet<_> = manifest
            .files
            .keys()
            .map(|name| name.split('/').next().unwrap_or("").to_owned())
            .collect();
        expected_names.extend(["manifest.json".into(), "pending.json".into()]);
        require(
            files::names(directory, 64)? == expected_names,
            "rendered archive extra/missing entries",
        )?;
        for subdir in ["assets", "fonts"] {
            platform::require_sealed(&directory.join(subdir), true)?;
            let names: BTreeSet<_> = manifest
                .files
                .keys()
                .filter_map(|name| name.strip_prefix(&format!("{subdir}/")).map(str::to_owned))
                .collect();
            require(
                files::names(&directory.join(subdir), 16)? == names,
                "rendered archive extra/missing resource entries",
            )?;
        }
        let mut verified = BTreeMap::new();
        for (name, digest) in &manifest.files {
            platform::require_sealed(&resources::relative(directory, name)?, false)?;
            let bytes = consume(
                &resources::relative(directory, name)?,
                digest.bytes as usize,
                budget,
            )?;
            require(
                bytes.len() as u64 == digest.bytes && files::hash(&bytes) == digest.sha256,
                "rendered archive file hash/size mismatch",
            )?;
            verified.insert(name.clone(), bytes);
        }
        validate_outputs(&manifest, &verified)?;
        Ok(VerifiedRenderedArchive {
            reference: expected.clone(),
            manifest,
            files: verified,
        })
    }
    /// Read-only. Incomplete work is never promoted, deleted or rerendered.
    pub fn recover(&self) -> Result<Vec<RecoveryEntry>> {
        self.recover_with_budget(RECOVERY_LIMIT)
    }
    pub fn recover_with_budget(&self, budget: usize) -> Result<Vec<RecoveryEntry>> {
        self.check()?;
        require(
            budget > 0 && budget <= RECOVERY_LIMIT,
            "invalid rendered recovery budget",
        )?;
        let mut budget = budget;
        let mut result = Vec::new();
        for (area, max) in [("ready", MAX_RECORDS), ("pending", MAX_PENDING)] {
            for name in files::names(&self.root.join(area), max)? {
                let directory = self.root.join(area).join(&name);
                let state = (|| -> Result<RecoveryState> {
                    files::private_directory(&directory)?;
                    if area == "ready" {
                        require(files::valid_hash(&name), "invalid ready render name")?;
                    } else {
                        require(
                            Uuid::parse_str(&name)
                                .is_ok_and(|id| !id.is_nil() && id.to_string() == name),
                            "invalid pending render name",
                        )?;
                    }
                    match std::fs::symlink_metadata(directory.join("manifest.json")) {
                        Err(error)
                            if error.kind() == std::io::ErrorKind::NotFound
                                && area == "pending" =>
                        {
                            // Do not call an unread partial tree corrupt. Bounded
                            // metadata-only diagnosis, no adoption of its bytes.
                            inspect_partial(&directory, 0)?;
                            Ok(RecoveryState::PendingIncomplete)
                        }
                        Err(error) => Err(error.into()),
                        Ok(_) => {
                            let bytes = consume(
                                &directory.join("manifest.json"),
                                MANIFEST_LIMIT,
                                &mut budget,
                            )?;
                            let manifest: RenderedManifest = files::decode(&bytes)?;
                            if area == "ready" {
                                require(manifest.archive_id == name, "ready render name mismatch")?;
                                platform::require_sealed(&directory, true)?;
                            }
                            self.verify_at(&directory, &reference(&manifest, &bytes), &mut budget)?;
                            Ok(if area == "ready" {
                                RecoveryState::RenderedRecordVerified
                            } else {
                                RecoveryState::PendingCompleteNotPublished
                            })
                        }
                    }
                })()
                .unwrap_or_else(|error| {
                    if error.downcast_ref::<ScanBudget>().is_some() {
                        RecoveryState::ScanIncompleteBudget
                    } else {
                        RecoveryState::Invalid
                    }
                });
                let incomplete = state == RecoveryState::ScanIncompleteBudget;
                result.push(RecoveryEntry {
                    name: format!("{area}/{name}"),
                    state,
                });
                if incomplete {
                    return Ok(result);
                }
            }
        }
        Ok(result)
    }
}
fn inspect_partial(root: &Path, depth: usize) -> Result<()> {
    require(depth <= 1, "rendered partial tree depth exceeds limit")?;
    for name in files::names(root, 64)? {
        let path = root.join(name);
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            inspect_partial(&path, depth + 1)?;
        } else {
            files::check_file(&path, MAX_PDF_BYTES)?;
        }
    }
    Ok(())
}
#[derive(Debug)]
struct ScanBudget;
impl std::fmt::Display for ScanBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rendered scan incomplete: read budget exhausted")
    }
}
impl std::error::Error for ScanBudget {}
fn consume(path: &Path, limit: usize, budget: &mut usize) -> Result<Vec<u8>> {
    let size = std::fs::symlink_metadata(path)?.len();
    if size <= limit as u64 && size > *budget as u64 {
        return Err(Box::new(ScanBudget));
    }
    let bytes = files::read(path, limit)?;
    *budget = budget.checked_sub(bytes.len()).ok_or(ScanBudget)?;
    Ok(bytes)
}
