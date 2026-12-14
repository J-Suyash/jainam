//! Read-only, sample-only preparation of completed sale invoices.
//!
//! Facts pin one completed document revision. They do not describe the current
//! editor, live customer/catalog data, or subsequent ledger settlements. Reading
//! and preparing them never completes a bill, posts stock/money, or issues an
//! invoice. The headless runtime stores explicitly confirmed shop settings,
//! prepared sample records and separately verified PDF/PNG sample archives.
//! Rendering remains sample-only; embedded UI and production issuance are separate.

pub mod adapter;
pub mod archive;
pub mod draft;
mod files;
mod inflate;
mod output;
mod platform;
pub mod presentation;
pub mod rendered;
pub mod renderer;
pub mod requests;
pub mod resources;
pub mod settings;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::sale_completion::SaleCompletionState;
use crate::sale_document::{SaleCalculationSnapshot, SaleCapture};

/// Owned, mutually matched capture/calculation/completion for one completed
/// sale revision. Load through `LocalStore::load_completed_sale_facts`; never
/// assemble this from the current editor and an independently loaded completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletedSaleFacts {
    pub document_id: Uuid,
    pub revision: i64,
    pub capture: SaleCapture,
    pub calculation: SaleCalculationSnapshot,
    pub completion: SaleCompletionState,
}

/// Metadata observed by the same SELECT as the selected frozen completion.
/// No newer draft content is decoded to obtain these revision heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaleRevisionHeads {
    pub current_saved_revision: i64,
    pub current_completed_revision: i64,
}

/// Owned source inspection result. A `None` revision request is pinned to
/// `facts.revision` on success; callers must use that value for later retries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedSaleSelection {
    pub facts: CompletedSaleFacts,
    /// None means the separately selected source is usable but current-head
    /// metadata was inconsistent and must be shown as unknown.
    pub heads: Option<SaleRevisionHeads>,
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned().into())
    }
}
