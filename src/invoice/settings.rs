//! Immutable versioned shop settings. Confirmation is an explicit action bound
//! to exact content, including the selected logo. It is not authentication.
//! Nothing is inferred from legacy files or the kit's sample business.json.
//! Hash chaining detects retained-history corruption, not malicious rewriting,
//! whole-history rollback/deletion, or proof that a particular operator clicked.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Result, adapter::text, files, require};

pub const MAX_SETTINGS_VERSIONS: usize = 1024;
const MAX_RECORD: usize = 32 * 1024;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING: usize = 64;
pub const REVIEWED_LOGO_SHA256: &str =
    "9f6d794722d58bcc98adb0e8cc1f59b3f749aa8d49d4185fac458bec35bb8504";
const REVIEWED_LOGO: &[u8] = include_bytes!("../../invoice-resources/assets/logo.jpg");

/// Only the reviewed, version-pinned kit logo or no logo is supported at this
/// checkpoint. Arbitrary logo paths/uploads require later image validation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogoChoice {
    #[default]
    None,
    ReviewedKitV1,
}

impl LogoChoice {
    pub fn sha256(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::ReviewedKitV1 => Some(REVIEWED_LOGO_SHA256),
        }
    }

    pub fn frozen_bytes(self) -> Result<Option<&'static [u8]>> {
        match self {
            Self::None => Ok(None),
            Self::ReviewedKitV1 => {
                require(
                    files::hash(REVIEWED_LOGO) == REVIEWED_LOGO_SHA256,
                    "reviewed invoice logo hash mismatch",
                )?;
                Ok(Some(REVIEWED_LOGO))
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShopSettings {
    pub display_name: String,
    pub legal_name: String,
    pub address: Vec<String>,
    pub contact: String,
    pub email: String,
    pub gstin: String,
    pub logo: LogoChoice,
    pub terms: Vec<String>,
    pub thank_you: String,
    pub signature_label: String,
}

pub(crate) fn lines(values: &[String], max_lines: usize, width: usize, field: &str) -> Result<()> {
    require(values.len() <= max_lines, "too many invoice text lines")?;
    for value in values {
        text(value, width, field)?;
    }
    Ok(())
}

impl ShopSettings {
    pub fn validate(&self) -> Result<()> {
        text(&self.display_name, 100, "shop display name")?;
        text(&self.legal_name, 100, "shop legal name")?;
        lines(&self.address, 4, 80, "shop address")?;
        text(&self.contact, 32, "shop contact")?;
        text(&self.email, 100, "shop email")?;
        text(&self.gstin, 24, "shop GSTIN")?;
        lines(&self.terms, 8, 160, "shop term")?;
        text(&self.thank_you, 100, "shop footer")?;
        text(&self.signature_label, 64, "shop signature label")?;
        self.logo.frozen_bytes()?;
        Ok(())
    }

    pub fn content_hash(&self) -> Result<String> {
        self.validate()?;
        // The resource digest is part of the content even though its UI choice
        // is a small enum. ReviewedKitV1 bytes must never be silently replaced.
        Ok(files::hash(&files::json(
            &(1_u32, self, self.logo.sha256()),
            MAX_RECORD,
        )?))
    }

    fn confirmable(&self) -> Result<()> {
        self.validate()?;
        require(
            !self.display_name.trim().is_empty()
                && !self.legal_name.trim().is_empty()
                && self.address.iter().any(|line| !line.trim().is_empty()),
            "confirmation requires explicit shop display/legal name and address",
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    content_sha256: String,
    confirmed_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsBody {
    schema_version: u32,
    version: u64,
    predecessor_sha256: Option<String>,
    content: ShopSettings,
    content_sha256: String,
    confirmation: Option<Confirmation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSnapshot {
    body: SettingsBody,
    record_sha256: String,
}

impl SettingsSnapshot {
    pub fn version(&self) -> u64 {
        self.body.version
    }
    pub fn content(&self) -> &ShopSettings {
        &self.body.content
    }
    pub fn content_hash(&self) -> &str {
        &self.body.content_sha256
    }
    pub fn record_hash(&self) -> &str {
        &self.record_sha256
    }

    pub fn validate(&self) -> Result<()> {
        require(
            self.body.schema_version == 1
                && self.body.version > 0
                && self.body.version <= MAX_SETTINGS_VERSIONS as u64,
            "unsupported invoice settings version",
        )?;
        require(
            (self.body.version == 1 && self.body.predecessor_sha256.is_none())
                || (self.body.version > 1
                    && self
                        .body
                        .predecessor_sha256
                        .as_deref()
                        .is_some_and(files::valid_hash)),
            "invalid settings predecessor",
        )?;
        require(
            self.body.content.content_hash()? == self.body.content_sha256,
            "shop settings content hash mismatch",
        )?;
        require(
            files::hash(&files::json(&self.body, MAX_RECORD)?) == self.record_sha256,
            "shop settings record hash mismatch",
        )?;
        if let Some(confirmation) = &self.body.confirmation {
            self.body.content.confirmable()?;
            require(
                confirmation.content_sha256 == self.body.content_sha256
                    && confirmation.confirmed_version == self.body.version,
                "shop settings confirmation mismatch",
            )?;
        }
        Ok(())
    }

    pub fn is_confirmed(&self) -> Result<bool> {
        self.validate()?;
        Ok(self.body.confirmation.is_some())
    }
}

/// Each successful save/confirmation creates a new immutable version. Concurrent
/// processes race on one numeric destination using RENAME_NOREPLACE, not an
/// in-process mutex, timestamps, or a check-then-overwriting rename.
#[derive(Clone, Debug)]
pub struct SettingsStore {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSettingsRecord {
    pub name: String,
    pub valid_record: bool,
}

#[derive(Debug)]
pub struct SettingsUpdate {
    root: PathBuf,
    snapshot: SettingsSnapshot,
}

impl SettingsStore {
    pub fn create(root: &Path) -> Result<Self> {
        files::create_private_directory(root)?;
        files::create_private_directory(&root.join("versions"))?;
        files::create_private_directory(&root.join("pending"))?;
        Self::open(root)
    }

    pub fn open(root: &Path) -> Result<Self> {
        let store = Self {
            root: root.to_path_buf(),
        };
        store.check_root()?;
        Ok(store)
    }

    fn check_root(&self) -> Result<()> {
        files::private_directory(&self.root)?;
        require(
            files::names(&self.root, 2)? == ["pending".to_owned(), "versions".to_owned()].into(),
            "unexpected settings store contents",
        )?;
        files::private_directory(&self.root.join("versions"))?;
        files::private_directory(&self.root.join("pending"))
    }

    pub fn load_latest(&self) -> Result<Option<SettingsSnapshot>> {
        self.check_root()?;
        let directory = self.root.join("versions");
        let names = files::names(&directory, MAX_SETTINGS_VERSIONS)?;
        let mut previous: Option<SettingsSnapshot> = None;
        let mut budget = MAX_HISTORY_BYTES;
        for (index, name) in names.iter().enumerate() {
            let version = index as u64 + 1;
            require(
                *name == format!("v{version:08}.json"),
                "settings history has a gap or invalid version path",
            )?;
            let bytes = files::read(&directory.join(name), MAX_RECORD.min(budget))?;
            budget = budget
                .checked_sub(bytes.len())
                .ok_or("settings history exceeds byte budget")?;
            let snapshot: SettingsSnapshot = files::decode(&bytes)?;
            snapshot.validate()?;
            require(
                snapshot.version() == version
                    && snapshot.body.predecessor_sha256.as_deref()
                        == previous.as_ref().map(SettingsSnapshot::record_hash),
                "settings history identity mismatch",
            )?;
            previous = Some(snapshot);
        }
        Ok(previous)
    }

    /// Read-only recovery evidence. Incomplete/losing writes are never adopted
    /// or deleted automatically; a published version always remains authoritative.
    pub fn pending_records(&self) -> Result<Vec<PendingSettingsRecord>> {
        self.check_root()?;
        let root = self.root.join("pending");
        let mut result = Vec::new();
        for name in files::names(&root, MAX_PENDING)? {
            let valid_record = (|| -> Result<()> {
                let id = name
                    .strip_suffix(".json")
                    .ok_or("invalid pending settings name")?;
                require(
                    Uuid::parse_str(id)
                        .is_ok_and(|value| !value.is_nil() && value.to_string() == id),
                    "invalid pending settings identity",
                )?;
                let snapshot: SettingsSnapshot =
                    files::decode(&files::read(&root.join(&name), MAX_RECORD)?)?;
                snapshot.validate()
            })()
            .is_ok();
            result.push(PendingSettingsRecord { name, valid_record });
        }
        Ok(result)
    }

    /// An edit ALWAYS clears confirmation, even if the text is unchanged.
    pub fn save(&self, expected_version: u64, content: ShopSettings) -> Result<SettingsSnapshot> {
        self.commit_update(self.prepare_save(expected_version, content)?)
    }

    /// Prepare an optimistic update before CAS; no version is reserved here.
    pub fn prepare_save(
        &self,
        expected_version: u64,
        content: ShopSettings,
    ) -> Result<SettingsUpdate> {
        content.validate()?;
        let current = self.expected(expected_version)?;
        self.prepare_update(current.as_ref(), content, false)
    }

    /// Explicit acknowledgement of exactly the content the operator reviewed.
    /// Optional blank GSTIN/contact/terms/logo remain blank, not guessed. This
    /// does not certify tax registration or authorize invoice issuance.
    pub fn confirm(
        &self,
        expected_version: u64,
        expected_content_hash: &str,
    ) -> Result<SettingsSnapshot> {
        let current = self
            .expected(expected_version)?
            .ok_or("no shop settings to confirm")?;
        require(
            files::valid_hash(expected_content_hash)
                && current.content_hash() == expected_content_hash,
            "shop settings changed since confirmation review",
        )?;
        current.content().confirmable()?;
        self.commit_update(self.prepare_update(Some(&current), current.content().clone(), true)?)
    }

    fn expected(&self, expected: u64) -> Result<Option<SettingsSnapshot>> {
        let current = self.load_latest()?;
        require(
            current.as_ref().map_or(0, SettingsSnapshot::version) == expected,
            "shop settings version conflict",
        )?;
        Ok(current)
    }

    fn prepare_update(
        &self,
        previous: Option<&SettingsSnapshot>,
        content: ShopSettings,
        confirmed: bool,
    ) -> Result<SettingsUpdate> {
        let version = previous.map_or(1, |old| old.version() + 1);
        require(
            version <= MAX_SETTINGS_VERSIONS as u64,
            "settings version budget exhausted",
        )?;
        let content_sha256 = content.content_hash()?;
        let body = SettingsBody {
            schema_version: 1,
            version,
            predecessor_sha256: previous.map(|old| old.record_hash().to_owned()),
            content,
            confirmation: confirmed.then(|| Confirmation {
                content_sha256: content_sha256.clone(),
                confirmed_version: version,
            }),
            content_sha256,
        };
        let snapshot = SettingsSnapshot {
            record_sha256: files::hash(&files::json(&body, MAX_RECORD)?),
            body,
        };
        snapshot.validate()?;
        Ok(SettingsUpdate {
            root: self.root.clone(),
            snapshot,
        })
    }

    pub fn commit_update(&self, update: SettingsUpdate) -> Result<SettingsSnapshot> {
        self.check_root()?;
        require(update.root == self.root, "settings update store mismatch")?;
        let snapshot = update.snapshot;
        snapshot.validate()?;
        let version = snapshot.version();
        let bytes = files::json(&snapshot, MAX_RECORD)?;
        let pending = self.root.join("pending");
        require(
            files::names(&pending, MAX_PENDING)?.len() < MAX_PENDING,
            "settings pending budget exhausted; review recovery",
        )?;
        let temporary = pending.join(format!("{}.json", Uuid::new_v4()));
        files::write_new(&temporary, &bytes)?;
        let destination = self
            .root
            .join("versions")
            .join(format!("v{version:08}.json"));
        require(
            files::publish(&temporary, &destination)?,
            "shop settings version conflict; pending record retained",
        )?;
        Ok(snapshot)
    }
}
