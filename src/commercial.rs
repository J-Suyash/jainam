//! Versioned commercial action boundary. Recording an operator's assertion is
//! not authentication or a remote payment instruction. Local execution receipts
//! never become authoritative financial recognition receipts in place.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::purchase_document::{AttributionSnapshot, PurchaseAttribution};
mod canonical;
pub use crate::returns::BillKind;
pub use canonical::{canonical, content_hash};

pub const ACTION_SCHEMA: &str = "commercial_action.v1";
pub const REPLAY_SCHEMA: &str = "commercial_replay.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Projection {
    Confirmed,
    LocalEffective,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillKey {
    pub kind: BillKind,
    pub document_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandContext {
    pub command_id: Uuid,
    pub attribution: PurchaseAttribution,
}

/// Installation identity must come from independently provisioned installation
/// state, not from a copied inventory database or the session's device UUID.
/// Production restore/high-water verification remains a release prerequisite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingContext {
    pub authority_id: Uuid,
    pub issuer_instance_id: Uuid,
    pub recorded_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedContext {
    pub installation: RecordingContext,
    pub attribution: AttributionSnapshot,
    pub authentication_evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayContext {
    pub authority_id: Uuid,
    /// The current transport sender, NEVER substituted for the recorded actor.
    pub authenticated_sender: Option<Uuid>,
    pub received_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceWitness {
    pub key: String,
    pub basis_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CausalOperation {
    pub action_id: Uuid,
    pub action_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillGuard {
    pub current_revision: i64,
    pub completed_revision: i64,
    pub revision_hash: String,
    pub commercial_basis_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditGuard {
    pub note_id: Uuid,
    pub commercial_basis_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenBillBasis {
    pub bill: BillKey,
    pub current_revision: i64,
    pub completed_revision: i64,
    pub revision_hash: String,
    pub party_id: Option<Uuid>,
    pub total: String,
    pub baseline_paid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuanceRef {
    pub note_id: Uuid,
    pub document_id: Uuid,
    pub action_id: Uuid,
    /// Actual saved origin revision, not an assumed revision 1.
    pub origin_revision: i64,
    /// Hash of the immutable promise (not of its containing action).
    pub issuance_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterBinding {
    pub counter_id: Uuid,
    pub authority_id: Uuid,
    pub issuer_instance_id: Uuid,
    pub code: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberClaim {
    pub counter: CounterBinding,
    pub fiscal_year_start: i32,
    pub serial: u32,
    pub rendered_number: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditCapture {
    pub document_id: Uuid,
    pub customer_party_id: Option<Uuid>,
    pub counter_id: Option<Uuid>,
    pub issue_date: String,
    pub amount: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenderMethod {
    Cash,
    Upi,
    Card,
    Bank,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettlementTender {
    Money {
        entry_id: Uuid,
        method: TenderMethod,
        amount: String,
        reference: String,
    },
    Credit {
        entry_id: Uuid,
        note_id: Uuid,
        amount: String,
        guard: CreditGuard,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommercialCommand {
    RegisterCounter {
        binding: CounterBinding,
    },
    SaveCreditDraft {
        expected_revision: i64,
        capture: CreditCapture,
    },
    IssueCredit {
        expected_revision: i64,
        capture: CreditCapture,
    },
    SettleBill {
        bill: BillKey,
        guard: BillGuard,
        tenders: Vec<SettlementTender>,
    },
    ReverseSettlement {
        entry_ids: Vec<Uuid>,
        reason: String,
        expected_resources: Vec<ResourceWitness>,
        money_reversal_confirmed: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercialRequest {
    pub context: CommandContext,
    pub command: CommercialCommand,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPromise {
    pub document_id: Uuid,
    pub note_id: Uuid,
    pub origin_revision: i64,
    pub customer_party_id: Uuid,
    pub amount: String,
    pub issue_date: String,
    pub reason: String,
    pub number: NumberClaim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoneyDirection {
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoneyFact {
    pub fact_id: Uuid,
    pub entry_id: Uuid,
    pub direction: MoneyDirection,
    pub amount: String,
    pub method: TenderMethod,
    pub reference: String,
    pub party_id: Option<Uuid>,
    pub compensates_fact_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClaimKind {
    CreditFunding {
        promise: DocumentPromise,
    },
    MoneyAllocation {
        bill: FrozenBillBasis,
        money_fact_id: Uuid,
    },
    CreditAllocation {
        bill: FrozenBillBasis,
        note: IssuanceRef,
    },
    SettlementReversal {
        original_entry_id: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercialClaim {
    pub claim_id: Uuid,
    pub requested_amount: String,
    pub effect: ClaimKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedFacts {
    pub documents: Vec<DocumentPromise>,
    pub money: Vec<MoneyFact>,
    pub claims: Vec<CommercialClaim>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalResult {
    CounterRegistered {
        binding: CounterBinding,
    },
    CreditDraftSaved {
        document_id: Uuid,
        revision: i64,
    },
    CreditIssued {
        issuance: IssuanceRef,
        number: String,
        amount: String,
    },
    BillSettled {
        entry_ids: Vec<Uuid>,
        requested_amount: String,
    },
    SettlementReversed {
        entry_ids: Vec<Uuid>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalReceipt {
    pub command_id: Uuid,
    pub local_sequence: i64,
    pub recorded_at_ms: i64,
    pub attribution: AttributionSnapshot,
    pub result: LocalResult,
}

/// Complete immutable domain envelope. The outer sync operation must retain its
/// own ID/kind/base hashes as well; a transport wrapper must hash those too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercialAction {
    pub schema: String,
    pub action_id: Uuid,
    pub authority_id: Uuid,
    pub raw_request_canonical: String,
    pub recorded_context: RecordedContext,
    pub causal_ops: Vec<CausalOperation>,
    pub observed_resources: Vec<ResourceWitness>,
    pub immutable_bills: Vec<FrozenBillBasis>,
    pub immutable_notes: Vec<IssuanceRef>,
    pub immutable_entries: Vec<SettlementEntryRef>,
    pub request: CommercialRequest,
    pub issued_facts: IssuedFacts,
    pub local_receipt: LocalReceipt,
}

/// Frozen original evidence permits retaining an already-executed reversal even
/// when its causal original has not arrived. Recognition still requires that
/// original action/hash and the original decision; this is not a trusted grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementEntryRef {
    pub action_id: Uuid,
    pub action_hash: String,
    pub claim: CommercialClaim,
    pub money: Option<MoneyFact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimDecision {
    pub claim_id: Uuid,
    pub recognized_amount: String,
    pub disputed_amount: String,
    pub capacity_excess_amount: String,
    pub held_backed_amount: String,
    /// A reversal withdraws disputed consumption without restoring credit.
    pub withdrawn_amount: String,
    pub reason_codes: Vec<String>,
    pub case_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercialCase {
    pub case_id: Uuid,
    pub action_id: Uuid,
    pub claim_id: Option<Uuid>,
    pub reason: String,
    pub resources: Vec<String>,
    pub disputed_amount: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommercialReplayReceipt {
    pub schema: String,
    pub action_id: Uuid,
    pub action_hash: String,
    pub ingest_ordinal: i64,
    pub replay_context: ReplayContext,
    pub decisions: Vec<ClaimDecision>,
    pub opened_cases: Vec<CommercialCase>,
    pub closed_cases: Vec<Uuid>,
    pub resource_transitions: Vec<ResourceTransition>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTransition {
    pub key: String,
    pub before_basis_hash: String,
    pub after_basis_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulledCommercialRecord {
    pub action: CommercialAction,
    pub replay_receipt: CommercialReplayReceipt,
    pub decision_hash: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    Imported,
    AlreadyImported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditNoteView {
    pub issuance: IssuanceRef,
    pub number: String,
    pub party_id: Uuid,
    pub issued_amount: String,
    pub recorded_net_uses: String,
    pub recorded_balance: String,
    pub recognized_funding: String,
    pub recognized_uses: String,
    pub pending_local_uses: String,
    pub held_amount: String,
    pub disputed_amount: String,
    pub redeemable_amount: String,
    pub blocked_cases: Vec<Uuid>,
    pub guard: CreditGuard,
    pub projection: Projection,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillBalanceView {
    pub basis: FrozenBillBasis,
    pub later_money_paid: String,
    pub credit_applied: String,
    pub pending_local_coverage: String,
    pub disputed_amount: String,
    pub current_due: String,
    pub blocked_cases: Vec<Uuid>,
    pub guard: BillGuard,
    pub projection: Projection,
}

#[derive(Debug)]
pub enum CommercialError {
    Storage(crate::storage::StorageError),
    Invalid(&'static str),
    NotFound(&'static str),
    CommandReused(Uuid),
    StaleRevision {
        document_id: Uuid,
        expected: i64,
        actual: i64,
    },
    StaleResource(String),
    InsufficientCredit {
        note_id: Uuid,
        requested: String,
        available: String,
    },
    BillOvercovered {
        requested: String,
        due: String,
    },
    WrongPartyOrSide,
    Blocked(String),
    AlreadyReversed(Uuid),
    Unsupported(&'static str),
    Corrupt(&'static str),
}

impl fmt::Display for CommercialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "{error}"),
            Self::Invalid(reason)
            | Self::NotFound(reason)
            | Self::Unsupported(reason)
            | Self::Corrupt(reason) => f.write_str(reason),
            Self::CommandReused(id) => write!(
                f,
                "commercial command {id} reused with different immutable content"
            ),
            Self::StaleRevision {
                document_id,
                expected,
                actual,
            } => write!(
                f,
                "commercial draft {document_id} revision mismatch: {expected} versus {actual}"
            ),
            Self::StaleResource(key) => write!(f, "commercial resource changed: {key}"),
            Self::InsufficientCredit {
                note_id,
                requested,
                available,
            } => write!(
                f,
                "note {note_id}: requested {requested}, available {available}"
            ),
            Self::BillOvercovered { requested, due } => {
                write!(f, "settlement {requested} exceeds bill due {due}")
            }
            Self::WrongPartyOrSide => f.write_str("credit belongs to another party or bill side"),
            Self::Blocked(key) => write!(f, "commercial resource blocked: {key}"),
            Self::AlreadyReversed(id) => write!(f, "settlement entry {id} already reversed"),
        }
    }
}

impl std::error::Error for CommercialError {}
impl From<crate::storage::StorageError> for CommercialError {
    fn from(value: crate::storage::StorageError) -> Self {
        Self::Storage(value)
    }
}
impl From<rusqlite::Error> for CommercialError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Storage(value.into())
    }
}
impl From<serde_json::Error> for CommercialError {
    fn from(value: serde_json::Error) -> Self {
        Self::Storage(value.into())
    }
}

pub type Result<T> = std::result::Result<T, CommercialError>;
