//! Immutable, namespace-scoped prepared-sample records.
//!
//! A prepared record is NOT a rendered/issued/printed invoice and contains no
//! PDF. Only this exact stage is supported here; no placeholder output can be
//! marked ready. Verification operates on archived bytes and the version-1
//! manifest, never today's adapter, templates, settings store or database.
//! Published records live under `prepared/`, NOT a renderer's `ready/` directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CompletedSaleFacts, Result, adapter, files, presentation::PresentationOverrides, require,
    settings::SettingsSnapshot,
};

const SOURCE_LIMIT: usize = 2 * 1024 * 1024;
const FILE_LIMIT: usize = 2 * 1024 * 1024;
const BUNDLE_LIMIT: usize = 4 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 16 * 1024;
const MAX_ARCHIVES: usize = 1024;
const MAX_PENDING: usize = 64;
const MAX_FILES: usize = 8;
const RECOVERY_BYTE_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArchiveNamespace(Uuid);

impl ArchiveNamespace {
    /// Caller supplies an explicit, backed-up DB/archive association. This is
    /// not inferred from paths, a device UUID, invoice text or shop identity.
    pub fn new(id: Uuid) -> Result<Self> {
        require(!id.is_nil(), "archive namespace must be non-nil")?;
        Ok(Self(id))
    }
    pub fn id(self) -> Uuid {
        self.0
    }
    fn validate(self) -> Result<()> {
        Self::new(self.0).map(|_| ())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArchiveStage {
    PreparedSample,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileDigest {
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    schema_version: u32,
    namespace: ArchiveNamespace,
    stage: ArchiveStage,
    source_kind: String,
    document_id: Uuid,
    revision: i64,
    source_sha256: String,
    settings_record_sha256: String,
    presentation_sha256: String,
    files: BTreeMap<String, FileDigest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    archive_id: String,
    binding: Binding,
}

impl Manifest {
    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }
    pub fn namespace(&self) -> ArchiveNamespace {
        self.binding.namespace
    }
    pub fn stage(&self) -> ArchiveStage {
        self.binding.stage
    }
    pub fn document_id(&self) -> Uuid {
        self.binding.document_id
    }
    pub fn revision(&self) -> i64 {
        self.binding.revision
    }
    pub fn files(&self) -> &BTreeMap<String, FileDigest> {
        &self.binding.files
    }

    fn validate(&self) -> Result<()> {
        self.binding.namespace.validate()?;
        require(
            self.binding.schema_version == 1
                && self.binding.source_kind == "completed-sale"
                && !self.binding.document_id.is_nil()
                && self.binding.revision > 0,
            "unsupported archive identity or manifest version",
        )?;
        for digest in [
            &self.archive_id,
            &self.binding.source_sha256,
            &self.binding.settings_record_sha256,
            &self.binding.presentation_sha256,
        ] {
            require(files::valid_hash(digest), "invalid archive digest")?;
        }
        require(
            files::hash(&files::json(&self.binding, MANIFEST_LIMIT)?) == self.archive_id,
            "archive identity hash mismatch",
        )?;
        let required: BTreeSet<String> = [
            "source.json",
            "invoice.json",
            "settings.json",
            "presentation.json",
            "terms.json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let actual: BTreeSet<String> = self.binding.files.keys().cloned().collect();
        let with_logo = required
            .iter()
            .cloned()
            .chain(["logo.jpg".to_owned()])
            .collect();
        require(
            actual == required || actual == with_logo,
            "archive has missing or unapproved files",
        )?;
        let mut total = 0_u64;
        for digest in self.binding.files.values() {
            require(
                files::valid_hash(&digest.sha256) && digest.bytes <= FILE_LIMIT as u64,
                "invalid archive file metadata",
            )?;
            total = total
                .checked_add(digest.bytes)
                .ok_or("archive byte overflow")?;
        }
        require(
            total <= BUNDLE_LIMIT as u64,
            "archive exceeds total byte budget",
        )?;
        require(
            self.binding.files["source.json"].sha256 == self.binding.source_sha256,
            "archive source digest mismatch",
        )
    }
}

/// Exact manifest digest plus explicit source/namespace identity. Persist this
/// reference with the external archive association; a document ID alone is not
/// enough to guess which archive was originally chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveReference {
    namespace: ArchiveNamespace,
    archive_id: String,
    manifest_sha256: String,
    document_id: Uuid,
    revision: i64,
    source_sha256: String,
}

impl ArchiveReference {
    pub fn namespace(&self) -> ArchiveNamespace {
        self.namespace
    }
    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }
    pub fn document_id(&self) -> Uuid {
        self.document_id
    }
    pub fn revision(&self) -> i64 {
        self.revision
    }
    pub fn source_hash(&self) -> &str {
        &self.source_sha256
    }
    pub fn validate(&self) -> Result<()> {
        self.namespace.validate()?;
        require(
            !self.document_id.is_nil()
                && self.revision > 0
                && files::valid_hash(&self.archive_id)
                && files::valid_hash(&self.manifest_sha256)
                && files::valid_hash(&self.source_sha256),
            "invalid explicit archive reference",
        )
    }
}

#[derive(Clone, Debug)]
pub struct PreparedSample {
    manifest: Manifest,
    manifest_bytes: Vec<u8>,
    files: BTreeMap<String, Vec<u8>>,
}

impl PreparedSample {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn reference(&self) -> ArchiveReference {
        reference(&self.manifest, &self.manifest_bytes)
    }
}

fn reference(manifest: &Manifest, bytes: &[u8]) -> ArchiveReference {
    ArchiveReference {
        namespace: manifest.namespace(),
        archive_id: manifest.archive_id.clone(),
        manifest_sha256: files::hash(bytes),
        document_id: manifest.document_id(),
        revision: manifest.revision(),
        source_sha256: manifest.binding.source_sha256.clone(),
    }
}

/// Sample-only first checkpoint. Confirming settings cannot remove A's sample
/// markers here, and there is deliberately no caller-supplied issue/sample flag.
pub fn prepare_sample(
    namespace: ArchiveNamespace,
    facts: &CompletedSaleFacts,
    settings: &SettingsSnapshot,
    presentation: &PresentationOverrides,
) -> Result<PreparedSample> {
    namespace.validate()?;
    let source = files::json(facts, SOURCE_LIMIT)?;
    settings.validate()?;
    presentation.validate()?;
    let mut invoice = adapter::prepare(facts)?;
    if settings.is_confirmed()? {
        invoice.note = invoice.note.replacen(
            "Shop settings are unconfirmed.",
            "Shop settings were explicitly confirmed for this sample; issuance is not enabled.",
            1,
        );
    }
    presentation.apply_to_sample(&mut invoice)?;
    require(
        invoice.sample && invoice.copy_label == "SAMPLE — NOT FOR ISSUE",
        "mandatory invoice sample status missing",
    )?;
    let mut payload = BTreeMap::from([
        ("source.json".to_owned(), source),
        (
            "invoice.json".to_owned(),
            files::json(&invoice, FILE_LIMIT)?,
        ),
        (
            "settings.json".to_owned(),
            files::json(settings, 32 * 1024)?,
        ),
        (
            "presentation.json".to_owned(),
            files::json(presentation, 16 * 1024)?,
        ),
        (
            "terms.json".to_owned(),
            files::json(
                presentation
                    .terms
                    .as_ref()
                    .unwrap_or(&settings.content().terms),
                16 * 1024,
            )?,
        ),
    ]);
    if let Some(logo) = settings.content().logo.frozen_bytes()? {
        payload.insert("logo.jpg".to_owned(), logo.to_vec());
    }
    let digests = payload
        .iter()
        .map(|(name, bytes)| {
            (
                name.clone(),
                FileDigest {
                    sha256: files::hash(bytes),
                    bytes: bytes.len() as u64,
                },
            )
        })
        .collect();
    let binding = Binding {
        schema_version: 1,
        namespace,
        stage: ArchiveStage::PreparedSample,
        source_kind: "completed-sale".to_owned(),
        document_id: facts.document_id,
        revision: facts.revision,
        source_sha256: files::hash(&payload["source.json"]),
        settings_record_sha256: settings.record_hash().to_owned(),
        presentation_sha256: presentation.content_hash()?,
        files: digests,
    };
    let manifest = Manifest {
        archive_id: files::hash(&files::json(&binding, MANIFEST_LIMIT)?),
        binding,
    };
    manifest.validate()?;
    let manifest_bytes = files::json(&manifest, MANIFEST_LIMIT)?;
    Ok(PreparedSample {
        manifest,
        manifest_bytes,
        files: payload,
    })
}

#[derive(Clone, Debug)]
pub struct VerifiedPreparedArchive {
    reference: ArchiveReference,
    manifest: Manifest,
    files: BTreeMap<String, Vec<u8>>,
}

impl VerifiedPreparedArchive {
    pub fn reference(&self) -> &ArchiveReference {
        &self.reference
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    /// Already verified exact bytes, not paths that might be swapped later.
    pub fn file_bytes(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamespaceRecord {
    schema_version: u32,
    namespace: ArchiveNamespace,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingRecord {
    schema_version: u32,
    namespace: ArchiveNamespace,
    archive_id: String,
    stage: ArchiveStage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    PreparedRecordVerified,
    RenderedRecordVerified,
    PendingIncomplete,
    PendingCompleteNotPublished,
    Invalid,
    /// Scan stopped before reading this record. Nothing unread is corruption.
    ScanIncompleteBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub name: String,
    pub state: RecoveryState,
}

#[derive(Clone, Debug)]
pub struct ArchiveStore {
    root: PathBuf,
    namespace: ArchiveNamespace,
}

/// Fully staged and verified candidate, ready for a single atomic no-replace
/// publication attempt. Separating staging from CAS also permits real process
/// race tests to rendezvous at the contested operation, not its fast path.
#[derive(Debug)]
pub struct StagedPreparedPublication {
    directory: PathBuf,
    reference: ArchiveReference,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedPublication {
    pub reference: ArchiveReference,
    pub newly_published: bool,
}

impl ArchiveStore {
    /// `root` must not exist. Its parent must already exist with no linked
    /// ancestors. No implicit association or reuse of another namespace.
    pub fn create(root: &Path, namespace: ArchiveNamespace) -> Result<Self> {
        namespace.validate()?;
        files::create_private_directory(root)?;
        files::write_new(
            &root.join("namespace.json"),
            &files::json(
                &NamespaceRecord {
                    schema_version: 1,
                    namespace,
                },
                1024,
            )?,
        )?;
        files::create_private_directory(&root.join("pending"))?;
        files::create_private_directory(&root.join("prepared"))?;
        Self::open(root, namespace)
    }

    pub fn open(root: &Path, namespace: ArchiveNamespace) -> Result<Self> {
        namespace.validate()?;
        let store = Self {
            root: root.to_path_buf(),
            namespace,
        };
        store.check_root()?;
        Ok(store)
    }

    fn check_root(&self) -> Result<()> {
        files::private_directory(&self.root)?;
        require(
            files::names(&self.root, 3)?
                == [
                    "namespace.json".to_owned(),
                    "pending".to_owned(),
                    "prepared".to_owned(),
                ]
                .into(),
            "unexpected archive root contents",
        )?;
        let record: NamespaceRecord =
            files::decode(&files::read(&self.root.join("namespace.json"), 1024)?)?;
        require(
            record.schema_version == 1 && record.namespace == self.namespace,
            "archive namespace association mismatch",
        )?;
        files::private_directory(&self.root.join("pending"))?;
        files::private_directory(&self.root.join("prepared"))
    }

    pub fn publish_prepared(&self, prepared: &PreparedSample) -> Result<ArchiveReference> {
        self.check_root()?;
        require(
            prepared.manifest.namespace() == self.namespace,
            "prepared record namespace mismatch",
        )?;
        prepared.manifest.validate()?;
        let expected = prepared.reference();
        let destination = self.root.join("prepared").join(expected.archive_id());
        match std::fs::symlink_metadata(&destination) {
            Ok(_) => {
                self.verify_prepared(&expected)?;
                return Ok(expected);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(self
            .publish_staged(self.stage_prepared(prepared)?)?
            .reference)
    }

    pub fn stage_prepared(&self, prepared: &PreparedSample) -> Result<StagedPreparedPublication> {
        self.check_root()?;
        prepared.manifest.validate()?;
        require(
            prepared.manifest.namespace() == self.namespace,
            "prepared record namespace mismatch",
        )?;
        let expected = prepared.reference();
        require(
            files::names(&self.root.join("prepared"), MAX_ARCHIVES)?.len() < MAX_ARCHIVES,
            "archive count budget exhausted",
        )?;
        let pending_root = self.root.join("pending");
        require(
            files::names(&pending_root, MAX_PENDING)?.len() < MAX_PENDING,
            "pending archive budget exhausted; review recovery",
        )?;
        let temporary = pending_root.join(Uuid::new_v4().to_string());
        files::create_private_directory(&temporary)?;
        let marker = PendingRecord {
            schema_version: 1,
            namespace: self.namespace,
            archive_id: expected.archive_id.clone(),
            stage: ArchiveStage::PreparedSample,
        };
        files::write_new(
            &temporary.join("pending.json"),
            &files::json(&marker, 1024)?,
        )?;
        for (name, bytes) in &prepared.files {
            files::write_new(&temporary.join(name), bytes)?;
        }
        files::write_new(&temporary.join("manifest.json"), &prepared.manifest_bytes)?;
        let mut budget = BUNDLE_LIMIT + MANIFEST_LIMIT + 1024;
        self.verify_at(&temporary, &expected, &mut budget)?;
        Ok(StagedPreparedPublication {
            directory: temporary,
            reference: expected,
        })
    }

    pub fn publish_staged(
        &self,
        candidate: StagedPreparedPublication,
    ) -> Result<PreparedPublication> {
        self.check_root()?;
        let expected = candidate.reference;
        require(
            expected.namespace == self.namespace
                && candidate.directory.parent() == Some(self.root.join("pending").as_path()),
            "staged publication store mismatch",
        )?;
        let mut budget = BUNDLE_LIMIT + MANIFEST_LIMIT + 1024;
        self.verify_at(&candidate.directory, &expected, &mut budget)?;
        // Kernel CAS is attempted even when another publisher just won.
        let newly_published = files::publish(
            &candidate.directory,
            &self.root.join("prepared").join(expected.archive_id()),
        )?;
        self.verify_prepared(&expected)?;
        Ok(PreparedPublication {
            reference: expected,
            newly_published,
        })
    }

    /// No adapter/settings/template/source recalculation. Missing/corrupt old
    /// archives fail; this never silently rebuilds an "original".
    pub fn verify_prepared(&self, expected: &ArchiveReference) -> Result<VerifiedPreparedArchive> {
        self.check_root()?;
        expected.validate()?;
        require(
            expected.namespace == self.namespace,
            "explicit reprint namespace mismatch",
        )?;
        let mut budget = BUNDLE_LIMIT + MANIFEST_LIMIT + 1024;
        self.verify_at(
            &self.root.join("prepared").join(&expected.archive_id),
            expected,
            &mut budget,
        )
    }

    fn verify_at(
        &self,
        directory: &Path,
        expected: &ArchiveReference,
        budget: &mut usize,
    ) -> Result<VerifiedPreparedArchive> {
        files::private_directory(directory)?;
        let manifest_bytes = consume(directory, "manifest.json", MANIFEST_LIMIT, budget)?;
        require(
            files::hash(&manifest_bytes) == expected.manifest_sha256,
            "archived manifest hash mismatch",
        )?;
        let manifest: Manifest = files::decode(&manifest_bytes)?;
        manifest.validate()?;
        require(
            reference(&manifest, &manifest_bytes) == *expected
                && manifest.namespace() == self.namespace,
            "archive source/namespace/reference mismatch",
        )?;
        let pending: PendingRecord =
            files::decode(&consume(directory, "pending.json", 1024, budget)?)?;
        require(
            pending.schema_version == 1
                && pending.namespace == self.namespace
                && pending.archive_id == manifest.archive_id
                && pending.stage == manifest.stage(),
            "archive pending/prepared marker mismatch",
        )?;
        let expected_names: BTreeSet<_> = manifest
            .files()
            .keys()
            .cloned()
            .chain(["manifest.json".to_owned(), "pending.json".to_owned()])
            .collect();
        require(
            files::names(directory, MAX_FILES)? == expected_names,
            "archive has extra or missing files",
        )?;
        let mut verified = BTreeMap::new();
        for (name, digest) in manifest.files() {
            let bytes = consume(directory, name, digest.bytes as usize, budget)?;
            require(
                bytes.len() as u64 == digest.bytes && files::hash(&bytes) == digest.sha256,
                "archived file hash/size mismatch",
            )?;
            verified.insert(name.clone(), bytes);
        }
        Ok(VerifiedPreparedArchive {
            reference: expected.clone(),
            manifest,
            files: verified,
        })
    }

    /// Read-only diagnosis only. It never deletes, renames, repairs, rerenders
    /// or promotes anything, including a valid complete pending directory.
    pub fn recover(&self) -> Result<Vec<RecoveryEntry>> {
        self.recover_with_budget(RECOVERY_BYTE_LIMIT)
    }

    /// Bounded partial diagnosis. ScanIncompleteBudget means this and later
    /// records were not fully inspected; callers must not label them corrupt.
    pub fn recover_with_budget(&self, read_budget: usize) -> Result<Vec<RecoveryEntry>> {
        self.check_root()?;
        require(
            read_budget > 0 && read_budget <= RECOVERY_BYTE_LIMIT,
            "invalid recovery read budget",
        )?;
        let mut result = Vec::new();
        let mut budget = read_budget;
        for name in files::names(&self.root.join("prepared"), MAX_ARCHIVES)? {
            let directory = self.root.join("prepared").join(&name);
            let state = (|| -> Result<()> {
                require(files::valid_hash(&name), "invalid prepared archive name")?;
                let bytes = consume(&directory, "manifest.json", MANIFEST_LIMIT, &mut budget)?;
                let manifest: Manifest = files::decode(&bytes)?;
                require(
                    manifest.archive_id == name,
                    "prepared directory identity mismatch",
                )?;
                self.verify_at(&directory, &reference(&manifest, &bytes), &mut budget)?;
                Ok(())
            })()
            .map_or_else(scan_error, |_| RecoveryState::PreparedRecordVerified);
            let incomplete = state == RecoveryState::ScanIncompleteBudget;
            result.push(RecoveryEntry {
                name: format!("prepared/{name}"),
                state,
            });
            if incomplete {
                return Ok(result);
            }
        }
        for name in files::names(&self.root.join("pending"), MAX_PENDING)? {
            let directory = self.root.join("pending").join(&name);
            let state = (|| -> Result<RecoveryState> {
                require(
                    Uuid::parse_str(&name).is_ok_and(|id| !id.is_nil() && id.to_string() == name),
                    "invalid pending name",
                )?;
                files::private_directory(&directory)?;
                let pending: PendingRecord =
                    files::decode(&consume(&directory, "pending.json", 1024, &mut budget)?)?;
                require(
                    pending.schema_version == 1
                        && pending.namespace == self.namespace
                        && files::valid_hash(&pending.archive_id),
                    "invalid pending marker",
                )?;
                match std::fs::symlink_metadata(directory.join("manifest.json")) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        // Inspect every partially written entry before labelling
                        // it incomplete; links/nonregular/excess output are invalid.
                        for entry in files::names(&directory, MAX_FILES)? {
                            consume(&directory, &entry, FILE_LIMIT, &mut budget)?;
                        }
                        Ok(RecoveryState::PendingIncomplete)
                    }
                    Err(error) => Err(error.into()),
                    Ok(_) => {
                        let bytes =
                            consume(&directory, "manifest.json", MANIFEST_LIMIT, &mut budget)?;
                        let manifest: Manifest = files::decode(&bytes)?;
                        self.verify_at(&directory, &reference(&manifest, &bytes), &mut budget)?;
                        Ok(RecoveryState::PendingCompleteNotPublished)
                    }
                }
            })()
            .unwrap_or_else(scan_error);
            let incomplete = state == RecoveryState::ScanIncompleteBudget;
            result.push(RecoveryEntry {
                name: format!("pending/{name}"),
                state,
            });
            if incomplete {
                return Ok(result);
            }
        }
        Ok(result)
    }
}

fn consume(root: &Path, name: &str, limit: usize, budget: &mut usize) -> Result<Vec<u8>> {
    let path = root.join(name);
    let size = std::fs::symlink_metadata(&path)?.len();
    // Budget exhaustion takes precedence over any structural/conformance
    // failure: those bytes were never read. This also covers a file exceeding
    // its per-file limit while the remaining scan budget is already smaller.
    if size > *budget as u64 {
        return Err(Box::new(ScanBudgetExhausted));
    }
    let bytes = files::read(&path, limit)?;
    *budget = budget.checked_sub(bytes.len()).ok_or(ScanBudgetExhausted)?;
    Ok(bytes)
}

#[derive(Debug)]
struct ScanBudgetExhausted;
impl std::fmt::Display for ScanBudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("archive scan incomplete: read budget exhausted")
    }
}
impl std::error::Error for ScanBudgetExhausted {}
fn scan_error(error: super::Error) -> RecoveryState {
    if error.downcast_ref::<ScanBudgetExhausted>().is_some() {
        RecoveryState::ScanIncompleteBudget
    } else {
        RecoveryState::Invalid
    }
}
