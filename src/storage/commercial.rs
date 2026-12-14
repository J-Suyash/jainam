//! Internal B1 kernel. No UI, authentication, payment execution or GL posting.
//! Immutable execution evidence is independent of financial recognition. All
//! externally callable in-tx seams require the caller to roll back on error.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use rust_decimal::Decimal;
use uuid::Uuid;

use super::LocalStore;
use crate::commercial::*;

mod engine;
mod evidence;
use engine::{State, evaluate, resources};
use evidence::{derive, prepare_local, validate_action};

pub const ACTION_HASH_DOMAIN: &str = "jainam.commercial-action.v1";
pub const DECISION_HASH_DOMAIN: &str = "jainam.commercial-decision.v1";
pub const PROMISE_HASH_DOMAIN: &str = "jainam.commercial-promise.v1";

impl LocalStore {
    /// Strict known-local validation under one write lock; retries compare the
    /// raw request BEFORE resolving current attribution or allocating anything.
    pub fn record_commercial_action(
        &mut self,
        request: CommercialRequest,
        context: RecordingContext,
    ) -> Result<LocalReceipt> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw = canonical(&request)?;
        if legacy_command_exists(&tx, request.context.command_id)? {
            return Err(CommercialError::CommandReused(request.context.command_id));
        }
        if let Some(action) = load_action(&tx, request.context.command_id)? {
            if action.raw_request_canonical != raw
                || action.authority_id != context.authority_id
                || action.recorded_context.installation.issuer_instance_id
                    != context.issuer_instance_id
            {
                return Err(CommercialError::CommandReused(request.context.command_id));
            }
            return Ok(action.local_receipt);
        }
        identity(request.context.command_id)?;
        identity(context.authority_id)?;
        identity(context.issuer_instance_id)?;
        require(context.recorded_at_ms >= 0, "negative recording time")?;
        let attribution = super::resolve_attribution(&tx, &request.context.attribution)?;
        let mut action = CommercialAction {
            schema: ACTION_SCHEMA.into(),
            action_id: request.context.command_id,
            authority_id: context.authority_id,
            raw_request_canonical: raw,
            recorded_context: RecordedContext {
                installation: context.clone(),
                attribution: attribution.clone(),
                authentication_evidence: "recorded_only".into(),
            },
            causal_ops: vec![],
            observed_resources: vec![],
            immutable_bills: vec![],
            immutable_notes: vec![],
            immutable_entries: vec![],
            local_receipt: LocalReceipt {
                command_id: request.context.command_id,
                local_sequence: sequence(&tx, "local_action")?,
                recorded_at_ms: context.recorded_at_ms,
                attribution,
                result: LocalResult::SettlementReversed { entry_ids: vec![] },
            },
            request,
            issued_facts: IssuedFacts::default(),
        };
        let state = load_state(&tx, Projection::LocalEffective)?;
        prepare_local(&tx, &state, &mut action)?;
        let (facts, result) = derive(&action)?;
        action.issued_facts = facts;
        action.local_receipt.result = result;
        let keys = resources(&action);
        action.observed_resources = keys
            .iter()
            .map(|key| {
                Ok(ResourceWitness {
                    key: key.clone(),
                    basis_hash: state.head(key)?,
                })
            })
            .collect::<Result<_>>()?;
        validate_action(&action)?;
        let evaluated = evaluate(&tx, &state, &action)?;
        require(
            evaluated.opened_cases.is_empty(),
            "local commercial action is not fully eligible",
        )?;
        insert_evidence(&tx, &action, true)?;
        if let CommercialCommand::SaveCreditDraft { capture, .. }
        | CommercialCommand::IssueCredit { capture, .. } = &action.request.command
        {
            let revision = match &action.local_receipt.result {
                LocalResult::CreditDraftSaved { revision, .. } => *revision,
                LocalResult::CreditIssued { issuance, .. } => issuance.origin_revision,
                _ => return Err(CommercialError::Corrupt("draft result kind mismatch")),
            };
            tx.execute("INSERT INTO commercial_draft_documents(document_id,current_revision,issued_action_id) VALUES(?1,?2,NULL)
                ON CONFLICT(document_id) DO UPDATE SET current_revision=excluded.current_revision",
                params![capture.document_id.to_string(), revision])?;
            tx.execute("INSERT INTO commercial_draft_revisions(document_id,revision,action_id,capture_json) VALUES(?1,?2,?3,?4)",
                params![capture.document_id.to_string(), revision, action.action_id.to_string(), canonical(capture)?])?;
            if matches!(
                action.request.command,
                CommercialCommand::IssueCredit { .. }
            ) {
                tx.execute("UPDATE commercial_draft_documents SET issued_action_id=?2 WHERE document_id=?1",
                    params![capture.document_id.to_string(), action.action_id.to_string()])?;
            }
        }
        // Drafts are intentionally local-only in B1. Never claim remote draft
        // ancestry is needed for the self-contained immutable issued promise.
        if !matches!(
            action.request.command,
            CommercialCommand::SaveCreditDraft { .. }
        ) {
            tx.execute(
                "INSERT INTO commercial_outbox(action_id,enqueue_ordinal) VALUES(?1,?2)",
                params![
                    action.action_id.to_string(),
                    action.local_receipt.local_sequence
                ],
            )?;
        }
        save_decisions(&tx, &action, &evaluated, "provisional")?;
        let mut after = state;
        after.apply(&action, &evaluated, true)?;
        persist_projection(&tx, &after, "provisional")?;
        tx.commit()?;
        Ok(action.local_receipt)
    }

    pub fn load_commercial_action(&self, id: Uuid) -> Result<Option<CommercialAction>> {
        load_action(&self.connection, id)
    }

    pub fn commercial_bill_balance(
        &self,
        bill: BillKey,
        projection: Projection,
    ) -> Result<BillBalanceView> {
        let tx = self.connection.unchecked_transaction()?;
        let state = load_state(&tx, projection)?;
        let result = state.bill_view(frozen_bill(&tx, &bill)?, projection)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn commercial_credit_note(
        &self,
        note_id: Uuid,
        projection: Projection,
    ) -> Result<CreditNoteView> {
        let tx = self.connection.unchecked_transaction()?;
        let result = load_state(&tx, projection)?.note_view(note_id, projection)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn commercial_resource_witness(
        &self,
        key: &str,
        projection: Projection,
    ) -> Result<ResourceWitness> {
        Ok(ResourceWitness {
            key: key.into(),
            basis_hash: load_state(&self.connection, projection)?.head(key)?,
        })
    }

    pub fn commercial_cases(&self, projection: Projection) -> Result<Vec<CommercialCase>> {
        Ok(load_state(&self.connection, projection)?
            .cases
            .into_values()
            .filter_map(|(case, closed)| closed.is_none().then_some(case))
            .collect())
    }
}

/// Authoritative facts-first seam. The host's provisional actions are excluded.
/// Semantic conflicts commit as evidence + zero/partial recognition + cases;
/// malformed or same-ID changed envelopes fail. Sender never replaces performer.
pub fn ingest_commercial_action_in_tx(
    tx: &Transaction<'_>,
    action: CommercialAction,
    context: ReplayContext,
) -> Result<PulledCommercialRecord> {
    if matches!(
        action.request.command,
        CommercialCommand::SaveCreditDraft { .. }
    ) {
        return Err(CommercialError::Unsupported(
            "commercial drafts are local-only in B1",
        ));
    }
    require(
        context.authority_id == action.authority_id,
        "commercial authority mismatch",
    )?;
    require(context.received_at_ms >= 0, "negative receive time")?;
    validate_action(&action)?;
    check_existing(tx, &action)?;
    if let Some(record) = load_confirmed_record(tx, action.action_id)? {
        return Ok(record);
    }
    let state = load_state(tx, Projection::Confirmed)?;
    let evaluation = evaluate(tx, &state, &action)?;
    let mut after = state.clone();
    after.apply(&action, &evaluation, false)?;
    let receipt = CommercialReplayReceipt {
        schema: REPLAY_SCHEMA.into(),
        action_id: action.action_id,
        action_hash: content_hash(ACTION_HASH_DOMAIN, &action)?,
        ingest_ordinal: sequence(tx, "authoritative_ingest")?,
        replay_context: context,
        decisions: evaluation.decisions.clone(),
        opened_cases: evaluation.opened_cases.clone(),
        closed_cases: evaluation.closed_cases.clone(),
        resource_transitions: resources(&action)
            .iter()
            .map(|key| {
                Ok(ResourceTransition {
                    key: key.clone(),
                    before_basis_hash: state.head(key)?,
                    after_basis_hash: after.head(key)?,
                })
            })
            .collect::<Result<_>>()?,
    };
    let record = PulledCommercialRecord {
        decision_hash: content_hash(DECISION_HASH_DOMAIN, &receipt)?,
        action,
        replay_receipt: receipt,
    };
    insert_evidence(tx, &record.action, false)?;
    store_confirmed(tx, &record, &evaluation, &after)?;
    tx.execute("INSERT INTO commercial_publish_outbox(action_id,ingest_ordinal,record_canonical) VALUES(?1,?2,?3)",
        params![record.action.action_id.to_string(), record.replay_receipt.ingest_ordinal, canonical(&record)?])?;
    rebase_pending(tx)?;
    Ok(record)
}

/// Import a complete ordered authoritative record, including the origin's own
/// sidecar. Local action/receipt bytes are not rewritten. A mismatched receipt
/// or predecessor is an error, so a durable transport inbox can retain it.
pub fn import_confirmed_action_in_tx(
    tx: &Transaction<'_>,
    record: PulledCommercialRecord,
) -> Result<ImportOutcome> {
    if matches!(
        record.action.request.command,
        CommercialCommand::SaveCreditDraft { .. }
    ) {
        return Err(CommercialError::Unsupported(
            "commercial drafts are local-only in B1",
        ));
    }
    validate_action(&record.action)?;
    check_existing(tx, &record.action)?;
    let receipt = &record.replay_receipt;
    require(
        receipt.schema == REPLAY_SCHEMA
            && receipt.action_id == record.action.action_id
            && receipt.action_hash == content_hash(ACTION_HASH_DOMAIN, &record.action)?
            && record.decision_hash == content_hash(DECISION_HASH_DOMAIN, receipt)?
            && receipt.replay_context.authority_id == record.action.authority_id
            && receipt.ingest_ordinal > 0,
        "invalid authoritative receipt identity",
    )?;
    if let Some(previous) = load_confirmed_record(tx, record.action.action_id)? {
        return if previous == record {
            Ok(ImportOutcome::AlreadyImported)
        } else {
            Err(CommercialError::CommandReused(record.action.action_id))
        };
    }
    let state = load_state(tx, Projection::Confirmed)?;
    let evaluated = evaluate(tx, &state, &record.action)?;
    require(
        evaluated.decisions == receipt.decisions
            && evaluated.opened_cases == receipt.opened_cases
            && evaluated.closed_cases == receipt.closed_cases,
        "authoritative decision does not match confirmed predecessors",
    )?;
    let mut after = state.clone();
    after.apply(&record.action, &evaluated, false)?;
    let transitions = resources(&record.action)
        .iter()
        .map(|key| {
            Ok(ResourceTransition {
                key: key.clone(),
                before_basis_hash: state.head(key)?,
                after_basis_hash: after.head(key)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    require(
        receipt.resource_transitions == transitions,
        "authoritative resource predecessor mismatch",
    )?;
    insert_evidence(tx, &record.action, false)?;
    store_confirmed(tx, &record, &evaluated, &after)?;
    // An imported ordinal cannot be reallocated if this replica later hosts the
    // authority. This is transport order only, never financial priority by clock.
    tx.execute("UPDATE commercial_sequences SET next_value=MAX(next_value,?1) WHERE name='authoritative_ingest'",
        [receipt.ingest_ordinal.checked_add(1).ok_or(CommercialError::Invalid("ingest ordinal exhausted"))?])?;
    rebase_pending(tx)?;
    Ok(ImportOutcome::Imported)
}

pub fn load_confirmed_record(
    connection: &Connection,
    id: Uuid,
) -> Result<Option<PulledCommercialRecord>> {
    let row: Option<(String, String)> = connection.query_row(
        "SELECT receipt_canonical,decision_hash FROM commercial_replay_receipts WHERE action_id=?1", [id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    row.map(|(raw, decision_hash)| {
        Ok(PulledCommercialRecord {
            action: load_action(connection, id)?
                .ok_or(CommercialError::Corrupt("receipt has no action"))?,
            replay_receipt: decode(&raw)?,
            decision_hash,
        })
    })
    .transpose()
}

fn store_confirmed(
    tx: &Transaction<'_>,
    record: &PulledCommercialRecord,
    evaluation: &engine::Evaluation,
    after: &State,
) -> Result<()> {
    let receipt = &record.replay_receipt;
    tx.execute("INSERT INTO commercial_replay_receipts(action_id,action_hash,receipt_canonical,decision_hash,ingest_ordinal) VALUES(?1,?2,?3,?4,?5)",
        params![receipt.action_id.to_string(), receipt.action_hash, canonical(receipt)?, record.decision_hash, receipt.ingest_ordinal])?;
    save_decisions(tx, &record.action, evaluation, "confirmed")?;
    persist_projection(tx, after, "confirmed")
}

fn check_existing(connection: &Connection, action: &CommercialAction) -> Result<()> {
    if legacy_command_exists(connection, action.action_id)? {
        return Err(CommercialError::CommandReused(action.action_id));
    }
    if let Some(previous) = load_action(connection, action.action_id)? {
        require_id(previous == *action, action.action_id)?;
    }
    Ok(())
}

fn legacy_command_exists(connection: &Connection, id: Uuid) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM purchase_commands WHERE command_id=?1
         UNION ALL SELECT 1 FROM purchase_completion_commands WHERE command_id=?1
         UNION ALL SELECT 1 FROM purchase_item_commands WHERE command_id=?1
         UNION ALL SELECT 1 FROM sale_commands WHERE command_id=?1
         UNION ALL SELECT 1 FROM sale_completion_commands WHERE command_id=?1 LIMIT 1",
            [id.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// A commercial action and a legacy command cannot share transport identity.
/// Keep existing request/receipt canonicalization intact; this checks only IDs.
pub(super) fn guard_legacy_command_id(
    connection: &Connection,
    id: Uuid,
) -> std::result::Result<(), super::StorageError> {
    if connection
        .query_row(
            "SELECT 1 FROM commercial_operations WHERE action_id=?1",
            [id.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some()
    {
        Err(super::StorageError::CommandReused { command_id: id })
    } else {
        Ok(())
    }
}

fn load_action(connection: &Connection, id: Uuid) -> Result<Option<CommercialAction>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT action_canonical FROM commercial_operations WHERE action_id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| decode(&raw)).transpose()
}

fn load_state(connection: &Connection, projection: Projection) -> Result<State> {
    let mut state = State::default();
    let mut statement = connection.prepare(
        "SELECT o.action_canonical,r.receipt_canonical FROM commercial_operations o
        JOIN commercial_replay_receipts r ON r.action_id=o.action_id ORDER BY r.ingest_ordinal",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (a, r) = row?;
        let action: CommercialAction = decode(&a)?;
        let receipt: CommercialReplayReceipt = decode(&r)?;
        state.apply(
            &action,
            &engine::Evaluation {
                decisions: receipt.decisions,
                opened_cases: receipt.opened_cases,
                closed_cases: receipt.closed_cases,
            },
            false,
        )?;
    }
    if projection == Projection::LocalEffective {
        for action in pending_actions(connection)? {
            let evaluation = load_provisional(connection, &action)?;
            state.apply(&action, &evaluation, true)?;
        }
    }
    Ok(state)
}

fn pending_actions(connection: &Connection) -> Result<Vec<CommercialAction>> {
    let mut statement = connection.prepare(
        "SELECT o.action_canonical FROM commercial_operations o
        LEFT JOIN commercial_replay_receipts r ON r.action_id=o.action_id
        WHERE o.locally_recorded=1 AND r.action_id IS NULL ORDER BY o.local_sequence",
    )?;
    statement
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|row| decode(&row?))
        .collect()
}

fn rebase_pending(tx: &Transaction<'_>) -> Result<()> {
    let mut state = load_state(tx, Projection::Confirmed)?;
    tx.execute(
        "DELETE FROM commercial_claim_decisions WHERE projection='provisional'",
        [],
    )?;
    for action in pending_actions(tx)? {
        let evaluation = evaluate(tx, &state, &action)?;
        save_decisions(tx, &action, &evaluation, "provisional")?;
        state.apply(&action, &evaluation, true)?;
    }
    persist_projection(tx, &state, "provisional")
}

fn load_provisional(
    connection: &Connection,
    action: &CommercialAction,
) -> Result<engine::Evaluation> {
    let mut decisions = Vec::new();
    for claim in &action.issued_facts.claims {
        let raw: String = connection.query_row("SELECT decision_json FROM commercial_claim_decisions WHERE projection='provisional' AND action_id=?1 AND claim_id=?2",
            params![action.action_id.to_string(), claim.claim_id.to_string()], |row| row.get(0))?;
        decisions.push(decode(&raw)?);
    }
    // Case/closure effects belong to each action and may change on a provisional
    // rebase. Store them as one replaceable projection event, NOT local receipt.
    let raw: Option<String> = connection.query_row("SELECT event_json FROM commercial_case_events WHERE action_id=?1 AND case_id=?1 AND event_kind='provisional_evaluation'",
        [action.action_id.to_string()], |row| row.get(0)).optional()?;
    let mut evaluation: engine::Evaluation = raw
        .map(|raw| decode(&raw))
        .transpose()?
        .ok_or(CommercialError::Corrupt("missing provisional evaluation"))?;
    require(
        evaluation.decisions == decisions,
        "provisional decisions disagree",
    )?;
    evaluation.decisions = decisions;
    Ok(evaluation)
}

fn save_decisions(
    connection: &Connection,
    action: &CommercialAction,
    e: &engine::Evaluation,
    projection: &str,
) -> Result<()> {
    for d in &e.decisions {
        connection.execute("INSERT INTO commercial_claim_decisions(action_id,claim_id,projection,recognized_amount,disputed_amount,held_backed_amount,capacity_excess_amount,decision_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![action.action_id.to_string(), d.claim_id.to_string(), projection, d.recognized_amount,d.disputed_amount,d.held_backed_amount,d.capacity_excess_amount,canonical(d)?])?;
    }
    if projection == "provisional" {
        connection.execute("INSERT INTO commercial_case_events(action_id,case_id,event_kind,event_json) VALUES(?1,?1,'provisional_evaluation',?2)
            ON CONFLICT(action_id,case_id,event_kind) DO UPDATE SET event_json=excluded.event_json", params![action.action_id.to_string(), canonical(e)?])?;
    }
    Ok(())
}

fn insert_evidence(connection: &Connection, action: &CommercialAction, local: bool) -> Result<()> {
    if load_action(connection, action.action_id)?.is_some() {
        return check_existing(connection, action);
    }
    let hash = content_hash(ACTION_HASH_DOMAIN, action)?;
    connection.execute("INSERT INTO commercial_operations(action_id,authority_id,operation_kind,request_canonical,action_canonical,action_hash,local_receipt_json,recorded_context_json,local_sequence,locally_recorded,recorded_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![action.action_id.to_string(),action.authority_id.to_string(),operation_kind(&action.request.command),action.raw_request_canonical,canonical(action)?,hash,canonical(&action.local_receipt)?,canonical(&action.recorded_context)?,local.then_some(action.local_receipt.local_sequence),i64::from(local),action.local_receipt.recorded_at_ms])?;
    for p in &action.issued_facts.documents {
        connection.execute("INSERT INTO commercial_promises(action_id,promise_id,document_id,note_id,origin_revision,issuance_hash,number_text,party_id,amount,promise_json) VALUES(?1,?2,?3,?2,?4,?5,?6,?7,?8,?9)",
            params![action.action_id.to_string(),p.note_id.to_string(),p.document_id.to_string(),p.origin_revision,content_hash(PROMISE_HASH_DOMAIN,p)?,p.number.rendered_number,p.customer_party_id.to_string(),p.amount,canonical(p)?])?;
        // Never reuse an observed printed serial, even when its promise is held.
        // This is a cached high-water, not proof a restored backup is complete.
        connection.execute("INSERT INTO commercial_number_sequences(counter_id,fiscal_year_start,next_value) VALUES(?1,?2,?3)
            ON CONFLICT(counter_id,fiscal_year_start) DO UPDATE SET next_value=MAX(next_value,excluded.next_value)",
            params![p.number.counter.counter_id.to_string(),p.number.fiscal_year_start,i64::from(p.number.serial)+1])?;
    }
    for fact in &action.issued_facts.money {
        connection.execute("INSERT INTO commercial_money_facts(action_id,fact_id,entry_id,fact_json) VALUES(?1,?2,?3,?4)",params![action.action_id.to_string(),fact.fact_id.to_string(),fact.entry_id.to_string(),canonical(fact)?])?;
        connection.execute("INSERT INTO commercial_fact_links(original_operation_id,effect_key,fact_id,action_id) VALUES(?1,?2,?3,?1)",
            params![action.action_id.to_string(),format!("money:{}",fact.entry_id),fact.fact_id.to_string()])?;
    }
    for claim in &action.issued_facts.claims {
        let (kind, bill, note, reverse) = match &claim.effect {
            ClaimKind::CreditFunding { promise } => ("funding", None, Some(promise.note_id), None),
            ClaimKind::MoneyAllocation { bill, .. } => ("money", Some(&bill.bill), None, None),
            ClaimKind::CreditAllocation { bill, note } => {
                ("credit", Some(&bill.bill), Some(note.note_id), None)
            }
            ClaimKind::SettlementReversal { original_entry_id } => {
                ("reversal", None, None, Some(*original_entry_id))
            }
        };
        connection.execute("INSERT INTO commercial_claims(action_id,claim_id,claim_kind,bill_kind,bill_document_id,note_id,reverses_entry_id,requested_amount,claim_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![action.action_id.to_string(),claim.claim_id.to_string(),kind,bill.map(|b|bill_kind(b.kind)),bill.map(|b|b.document_id.to_string()),note.map(|id|id.to_string()),reverse.map(|id|id.to_string()),claim.requested_amount,canonical(claim)?])?;
    }
    for parent in &action.causal_ops {
        connection.execute("INSERT INTO commercial_action_dependencies(action_id,parent_action_id,parent_hash) VALUES(?1,?2,?3)",params![action.action_id.to_string(),parent.action_id.to_string(),parent.action_hash])?;
    }
    for resource in &action.observed_resources {
        connection.execute("INSERT INTO commercial_action_resources(action_id,resource_key,observed_basis_hash) VALUES(?1,?2,?3)",params![action.action_id.to_string(),resource.key,resource.basis_hash])?;
    }
    Ok(())
}

// Projection registries are intentionally disposable and separate from raw
// facts/immutable confirmed receipts. LocalEffective rows represent the merged
// overlay; confirmed replay never consults them.
fn persist_projection(connection: &Connection, state: &State, p: &str) -> Result<()> {
    for table in [
        "commercial_case_resources",
        "commercial_cases",
        "commercial_counters",
        "commercial_recognized_notes",
        "commercial_recognized_numbers",
        "commercial_recognized_entries",
        "commercial_recognized_reversals",
        "commercial_resource_heads",
    ] {
        connection.execute(&format!("DELETE FROM {table} WHERE projection=?1"), [p])?;
    }
    for (id, (binding, action)) in &state.counters {
        connection.execute("INSERT INTO commercial_counters(projection,counter_id,authority_id,issuer_instance_id,code,binding_json,action_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![p,id.to_string(),binding.authority_id.to_string(),binding.issuer_instance_id.to_string(),binding.code,canonical(binding)?,action.to_string()])?;
    }
    for note in state.notes.values().filter(|n| n.funding > Decimal::ZERO) {
        connection.execute("INSERT INTO commercial_recognized_notes(projection,note_id,document_id,action_id,issuance_hash) VALUES(?1,?2,?3,?4,?5)",
            params![p,note.issuance.note_id.to_string(),note.issuance.document_id.to_string(),note.issuance.action_id.to_string(),note.issuance.issuance_hash])?;
        let number = &note.promise.number;
        connection.execute("INSERT INTO commercial_recognized_numbers(projection,authority_id,rendered_number,counter_id,fiscal_year_start,serial,action_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![p,number.counter.authority_id.to_string(),number.rendered_number,number.counter.counter_id.to_string(),number.fiscal_year_start,number.serial,note.issuance.action_id.to_string()])?;
    }
    for (id, entry) in &state.entries {
        connection.execute("INSERT INTO commercial_recognized_entries(projection,entry_id,action_id) VALUES(?1,?2,?3)",params![p,id.to_string(),entry.original.action_id.to_string()])?;
        if let Some(reversed) = entry.reversed_by {
            connection.execute("INSERT INTO commercial_recognized_reversals(projection,original_entry_id,action_id) VALUES(?1,?2,?3)",params![p,id.to_string(),reversed.to_string()])?;
        }
    }
    for (id, (case, closed)) in &state.cases {
        connection.execute("INSERT INTO commercial_cases(projection,case_id,action_id,case_json,closed_by_action_id) VALUES(?1,?2,?3,?4,?5)",params![p,id.to_string(),case.action_id.to_string(),canonical(case)?,closed.map(|id|id.to_string())])?;
        for resource in &case.resources {
            connection.execute("INSERT INTO commercial_case_resources(projection,case_id,resource_key) VALUES(?1,?2,?3)",params![p,id.to_string(),resource])?;
        }
    }
    for key in state.heads.keys() {
        connection.execute("INSERT INTO commercial_resource_heads(projection,resource_key,basis_hash) VALUES(?1,?2,?3)",params![p,key,state.head(key)?])?;
    }
    Ok(())
}

/// One joined read selects the completed capture/calculation/state. A newer
/// draft affects only the optimistic current_revision guard, never old prices.
fn frozen_bill(connection: &Connection, bill: &BillKey) -> Result<FrozenBillBasis> {
    identity(bill.document_id)?;
    let prefix = bill_kind(bill.kind);
    let sql = format!("SELECT d.current_revision,c.revision,r.capture_json,r.snapshot_json,c.state_json
        FROM {prefix}_documents d JOIN {prefix}_completions c ON c.document_id=d.id AND c.revision=d.current_completed_revision
        JOIN {prefix}_document_revisions r ON r.document_id=c.document_id AND r.revision=c.revision WHERE d.id=?1");
    let row: Option<(i64, i64, String, Option<String>, String)> = connection
        .query_row(&sql, [bill.document_id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()?;
    let (current_revision, completed_revision, capture, snapshot, state) =
        row.ok_or(CommercialError::NotFound("completed bill not found"))?;
    let snapshot = snapshot.ok_or(CommercialError::Corrupt("completed calculation missing"))?;
    let (party_id, total, paid) = match bill.kind {
        BillKind::Purchase => {
            let c: crate::purchase_document::PurchaseCapture = decode(&capture)?;
            let s: crate::purchase_completion::PurchaseCompletionState = decode(&state)?;
            let calculation: crate::purchase_document::CalculationSnapshot = decode(&snapshot)?;
            require(
                c.document_id == bill.document_id
                    && s.completed_revision == completed_revision
                    && calculation == s.snapshot
                    && calculation.bill.payable == s.payable,
                "completed purchase facts disagree",
            )?;
            validate_baseline(
                &s.payable,
                &s.paid,
                &s.balance,
                s.payments.iter().map(|p| p.amount.as_str()),
            )?;
            (c.supplier.party_id, s.payable, s.paid)
        }
        BillKind::Sale => {
            let c: crate::sale_document::SaleCapture = decode(&capture)?;
            let s: crate::sale_completion::SaleCompletionState = decode(&state)?;
            let calculation: crate::sale_document::SaleCalculationSnapshot = decode(&snapshot)?;
            require(
                c.document_id == bill.document_id
                    && s.completed_revision == completed_revision
                    && calculation == s.snapshot
                    && calculation.bill.payable == s.total,
                "completed sale facts disagree",
            )?;
            validate_baseline(
                &s.total,
                &s.paid,
                &s.balance,
                s.payments.iter().map(|p| p.amount.as_str()),
            )?;
            (c.customer.party_id, s.total, s.paid)
        }
    };
    Ok(FrozenBillBasis {
        bill: bill.clone(),
        current_revision,
        completed_revision,
        revision_hash: content_hash(
            "jainam.commercial-completed-basis.v1",
            &(
                bill,
                completed_revision,
                serde_json::from_str::<serde_json::Value>(&capture)?,
                serde_json::from_str::<serde_json::Value>(&snapshot)?,
                serde_json::from_str::<serde_json::Value>(&state)?,
            ),
        )?,
        party_id,
        total: text(amount(&total, false)?),
        baseline_paid: text(amount(&paid, false)?),
    })
}

/// Conservative internal B1 guard: preserve every active external allocation,
/// including disputed recorded evidence. Fully reversed entries release it.
/// Guarded financial edits/composite completion are a later explicit seam.
pub(super) fn guard_legacy_completion(
    connection: &Connection,
    bill: BillKey,
) -> std::result::Result<(), super::StorageError> {
    let state = load_state(connection, Projection::LocalEffective).map_err(|_| {
        super::StorageError::CorruptDocument("commercial completion guard could not be read")
    })?;
    let active = state.has_active_bill_evidence(&bill);
    if active {
        Err(super::StorageError::CommercialGuardRequired)
    } else {
        Ok(())
    }
}

fn validate_baseline<'a>(
    total: &str,
    paid: &str,
    balance: &str,
    mut payments: impl Iterator<Item = &'a str>,
) -> Result<()> {
    let sum = payments.try_fold(Decimal::ZERO, |s, p| add(s, amount(p, true)?))?;
    require(
        sum == amount(paid, false)? && sub(amount(total, false)?, sum)? == amount(balance, false)?,
        "completed payment facts disagree",
    )
}

pub fn bill_resource(bill: &BillKey) -> String {
    format!("bill:{}:{}", bill_kind(bill.kind), bill.document_id)
}
pub fn note_resource(note: Uuid) -> String {
    format!("customer-note:{note}")
}
pub fn entry_resource(entry: Uuid) -> String {
    format!("settlement-entry:{entry}")
}
fn bill_kind(kind: BillKind) -> &'static str {
    match kind {
        BillKind::Purchase => "purchase",
        BillKind::Sale => "sale",
    }
}
fn operation_kind(c: &CommercialCommand) -> &'static str {
    match c {
        CommercialCommand::RegisterCounter { .. } => "counter.register",
        CommercialCommand::SaveCreditDraft { .. } => "adjustment.draft.save",
        CommercialCommand::IssueCredit { .. } => "credit.issue",
        CommercialCommand::SettleBill { .. } => "settlement.post",
        CommercialCommand::ReverseSettlement { .. } => "settlement.reverse",
    }
}
fn identity(id: Uuid) -> Result<()> {
    require(!id.is_nil(), "nil commercial identity")
}
fn require(test: bool, reason: &'static str) -> Result<()> {
    if test {
        Ok(())
    } else {
        Err(CommercialError::Invalid(reason))
    }
}
fn require_id(test: bool, id: Uuid) -> Result<()> {
    if test {
        Ok(())
    } else {
        Err(CommercialError::CommandReused(id))
    }
}
fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|_| CommercialError::Corrupt("malformed commercial snapshot"))
}
fn sequence(c: &Connection, name: &str) -> Result<i64> {
    let next: i64 = c.query_row(
        "SELECT next_value FROM commercial_sequences WHERE name=?1",
        [name],
        |r| r.get(0),
    )?;
    c.execute(
        "UPDATE commercial_sequences SET next_value=?2 WHERE name=?1",
        params![
            name,
            next.checked_add(1)
                .ok_or(CommercialError::Invalid("commercial sequence exhausted"))?
        ],
    )?;
    Ok(next)
}
fn stable(action: Uuid, label: &str) -> Uuid {
    Uuid::new_v5(&action, label.as_bytes())
}
fn amount(raw: &str, positive: bool) -> Result<Decimal> {
    let raw = raw.trim();
    require(
        !raw.is_empty()
            && raw
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b'+'),
        "invalid commercial money",
    )?;
    let value = Decimal::from_str_exact(raw)
        .map_err(|_| CommercialError::Invalid("invalid commercial money"))?
        .normalize();
    require(
        value.scale() <= 2 && value >= Decimal::ZERO && (!positive || value > Decimal::ZERO),
        "commercial money must be positive paise",
    )?;
    Ok(value)
}
fn text(d: Decimal) -> String {
    d.normalize().to_string()
}
fn add(a: Decimal, b: Decimal) -> Result<Decimal> {
    combine(a, b, false)
}
fn sub(a: Decimal, b: Decimal) -> Result<Decimal> {
    combine(a, b, true)
}
fn combine(a: Decimal, b: Decimal, subtract: bool) -> Result<Decimal> {
    let (a, b) = (a.normalize(), b.normalize());
    let scale = a.scale().max(b.scale());
    let a = a
        .mantissa()
        .checked_mul(10_i128.pow(scale - a.scale()))
        .ok_or(CommercialError::Invalid("commercial arithmetic overflow"))?;
    let b = b
        .mantissa()
        .checked_mul(10_i128.pow(scale - b.scale()))
        .ok_or(CommercialError::Invalid("commercial arithmetic overflow"))?;
    let mut n = if subtract {
        a.checked_sub(b)
    } else {
        a.checked_add(b)
    }
    .ok_or(CommercialError::Invalid("commercial arithmetic overflow"))?;
    let mut scale = scale;
    while scale > 0 && n % 10 == 0 {
        n /= 10;
        scale -= 1;
    }
    Decimal::try_from_i128_with_scale(n, scale)
        .map_err(|_| CommercialError::Invalid("commercial arithmetic overflow"))
}
