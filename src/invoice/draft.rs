//! Explicit, frozen, priced DRAFT input. This is not CompletedSaleFacts and
//! contains no SaleCompletionState, payments, issued number or posting claim.
//! It can be assembled from one SavedSaleDocument (never its live party display).
//! No database reads/writes, recalculation or changes to the completed reader.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::sale_document::{SaleCalculationSnapshot, SaleCapture};
use crate::storage::SavedSaleDocument;

use super::{
    Result, adapter, archive::ArchiveNamespace, files, presentation::PresentationOverrides,
    require, settings::SettingsSnapshot,
};

const SOURCE_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftSaleFacts {
    pub document_id: Uuid,
    /// An explicit saved revision, not an invented completion revision.
    pub revision: i64,
    pub capture: SaleCapture,
    pub calculation: SaleCalculationSnapshot,
}

impl DraftSaleFacts {
    pub fn from_saved(document: &SavedSaleDocument) -> Result<Self> {
        require(
            document.issues.is_empty(),
            "draft calculation has unresolved issues",
        )?;
        let facts = Self {
            document_id: document.capture.document_id,
            revision: document.revision,
            capture: document.capture.clone(),
            calculation: document
                .calculation
                .clone()
                .ok_or("draft has no frozen calculation")?,
        };
        facts.validate()?;
        Ok(facts)
    }

    pub fn validate(&self) -> Result<()> {
        // Includes raw, unprinted capture fields. Never create unbounded JSON.
        files::json(self, SOURCE_LIMIT)?;
        require(
            !self.document_id.is_nil()
                && self.document_id == self.capture.document_id
                && self.revision > 0,
            "draft document/revision identity mismatch",
        )?;
        adapter::validate_snapshot(&self.capture, &self.calculation, true)?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftReference {
    schema_version: u32,
    namespace: ArchiveNamespace,
    document_id: Uuid,
    revision: i64,
    source_sha256: String,
}

impl DraftReference {
    pub fn namespace(&self) -> ArchiveNamespace {
        self.namespace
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
        ArchiveNamespace::new(self.namespace.id())?;
        require(
            self.schema_version == 1
                && !self.document_id.is_nil()
                && self.revision > 0
                && files::valid_hash(&self.source_sha256),
            "invalid explicit draft reference",
        )
    }
}

/// In-memory prepared DRAFT, not a B1 prepared-completed archive. The renderer
/// freezes these same bytes into a distinct rendered source kind. No caller
/// flag can make this a completed or production invoice.
#[derive(Clone, Debug)]
pub struct PreparedDraft {
    pub(crate) reference: DraftReference,
    pub(crate) settings: SettingsSnapshot,
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

impl PreparedDraft {
    pub fn reference(&self) -> &DraftReference {
        &self.reference
    }
    pub fn file_bytes(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }
}

pub fn prepare_sample(
    namespace: ArchiveNamespace,
    facts: &DraftSaleFacts,
    settings: &SettingsSnapshot,
    presentation: &PresentationOverrides,
) -> Result<PreparedDraft> {
    ArchiveNamespace::new(namespace.id())?;
    facts.validate()?;
    settings.validate()?;
    presentation.validate()?;
    let source = files::json(facts, SOURCE_LIMIT)?;
    let mut invoice = adapter::prepare_priced_display(&facts.capture, &facts.calculation, "draft")?;
    invoice.title = "SALE DRAFT".into();
    if invoice.number.trim().is_empty() {
        invoice.number = "DRAFT (number unassigned)".into();
    }
    invoice.copy_label = "DRAFT — SAMPLE — NOT FOR ISSUE".into();
    let confirmation = if settings.is_confirmed()? {
        "Shop settings were explicitly confirmed; issuance is not enabled."
    } else {
        "Shop settings are unconfirmed."
    };
    invoice.note = format!(
        "DRAFT — SAMPLE — NOT FOR ISSUE. {confirmation} Captured draft revision {}. Settlement is pending: no payments or balance are asserted; rendering posts no stock or money.{}",
        facts.revision, invoice.note
    );
    presentation.apply_to_sample(&mut invoice)?;
    require(
        invoice.sample
            && invoice.copy_label == "DRAFT — SAMPLE — NOT FOR ISSUE"
            && invoice.paid.is_empty()
            && invoice.balance.is_empty()
            && invoice.payments.is_empty(),
        "mandatory draft/unsettled status missing",
    )?;
    // Serialize only: do not deserialize a flattened Invoice or change A's DTO.
    #[derive(Serialize)]
    struct DraftInvoice {
        #[serde(flatten)]
        invoice: adapter::Invoice,
        draft: bool,
    }
    let reference = DraftReference {
        schema_version: 1,
        namespace,
        document_id: facts.document_id,
        revision: facts.revision,
        source_sha256: files::hash(&source),
    };
    reference.validate()?;
    let files = BTreeMap::from([
        ("source.json".into(), source),
        (
            "invoice.json".into(),
            files::json(
                &DraftInvoice {
                    invoice,
                    draft: true,
                },
                SOURCE_LIMIT,
            )?,
        ),
        ("settings.json".into(), files::json(settings, 32 * 1024)?),
        (
            "presentation.json".into(),
            files::json(presentation, 16 * 1024)?,
        ),
        (
            "terms.json".into(),
            files::json(
                presentation
                    .terms
                    .as_ref()
                    .unwrap_or(&settings.content().terms),
                16 * 1024,
            )?,
        ),
    ]);
    Ok(PreparedDraft {
        reference,
        settings: settings.clone(),
        files,
    })
}
