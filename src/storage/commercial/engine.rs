//! Shared claim evaluator and event-derived current position. No SQL arithmetic.
use super::*;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Evaluation {
    pub decisions: Vec<ClaimDecision>,
    pub opened_cases: Vec<CommercialCase>,
    pub closed_cases: Vec<Uuid>,
}

#[derive(Clone, Default)]
pub(super) struct State {
    pub counters: BTreeMap<Uuid, (CounterBinding, Uuid)>,
    pub notes: BTreeMap<Uuid, Note>,
    pub entries: BTreeMap<Uuid, Entry>,
    observations: Vec<Entry>,
    pub cases: BTreeMap<Uuid, (CommercialCase, Option<Uuid>)>,
    pub heads: BTreeMap<String, BTreeMap<Uuid, String>>,
    pub actions: BTreeMap<Uuid, String>,
}

#[derive(Clone)]
pub(super) struct Note {
    pub promise: DocumentPromise,
    pub issuance: IssuanceRef,
    pub funding: Decimal,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub original: SettlementEntryRef,
    pub decision: ClaimDecision,
    pub pending: bool,
    pub reversed_by: Option<Uuid>,
}

impl State {
    pub fn head(&self, key: &str) -> Result<String> {
        content_hash(
            "jainam.commercial-resource.v1",
            &(key, self.heads.get(key).cloned().unwrap_or_default()),
        )
    }
    pub fn open_cases(&self, key: &str) -> Vec<Uuid> {
        self.cases
            .iter()
            .filter(|(_, (c, closed))| closed.is_none() && c.resources.iter().any(|r| r == key))
            .map(|(id, _)| *id)
            .collect()
    }
    pub fn apply(
        &mut self,
        action: &CommercialAction,
        e: &Evaluation,
        pending: bool,
    ) -> Result<()> {
        let action_hash = content_hash(ACTION_HASH_DOMAIN, action)?;
        if let CommercialCommand::RegisterCounter { binding } = &action.request.command {
            if e.opened_cases.is_empty() {
                self.counters
                    .entry(binding.counter_id)
                    .or_insert((binding.clone(), action.action_id));
            }
        }
        for (claim, decision) in action.issued_facts.claims.iter().zip(&e.decisions) {
            match &claim.effect {
                ClaimKind::CreditFunding { promise } => {
                    self.notes.entry(promise.note_id).or_insert(Note {
                        promise: promise.clone(),
                        issuance: issuance(action.action_id, promise)?,
                        funding: amount(&decision.recognized_amount, false)?,
                    });
                }
                ClaimKind::MoneyAllocation { .. } | ClaimKind::CreditAllocation { .. } => {
                    let entry = Entry {
                        original: SettlementEntryRef {
                            action_id: action.action_id,
                            action_hash: action_hash.clone(),
                            claim: claim.clone(),
                            money: action
                                .issued_facts
                                .money
                                .iter()
                                .find(|m| m.entry_id == claim.claim_id)
                                .cloned(),
                        },
                        decision: decision.clone(),
                        pending,
                        reversed_by: None,
                    };
                    self.observations.push(entry.clone());
                    self.entries.entry(claim.claim_id).or_insert(entry);
                }
                ClaimKind::SettlementReversal { original_entry_id } => {
                    if decision.reason_codes.is_empty() {
                        let original = self.entries.get_mut(original_entry_id).ok_or(
                            CommercialError::Corrupt("accepted reversal missing original"),
                        )?;
                        require(
                            original.reversed_by.is_none(),
                            "duplicate accepted reversal",
                        )?;
                        original.reversed_by = Some(action.action_id);
                        for observation in &mut self.observations {
                            if observation.original == original.original {
                                observation.reversed_by = Some(action.action_id);
                            }
                        }
                    }
                }
            }
        }
        for case in &e.opened_cases {
            self.cases.insert(case.case_id, (case.clone(), None));
        }
        for id in &e.closed_cases {
            let case = self
                .cases
                .get_mut(id)
                .ok_or(CommercialError::Corrupt("closing unknown case"))?;
            case.1 = Some(action.action_id);
        }
        let effect_hash = content_hash("jainam.commercial-resource-effect.v1", &(&action_hash, e))?;
        for key in resources(action) {
            self.heads
                .entry(key)
                .or_default()
                .insert(action.action_id, effect_hash.clone());
        }
        self.actions.insert(action.action_id, action_hash);
        Ok(())
    }
    fn note_components(&self, id: Uuid) -> Result<(Decimal, Decimal, Decimal, Decimal, Decimal)> {
        let mut recorded = Decimal::ZERO;
        let mut recognized = Decimal::ZERO;
        let mut held = Decimal::ZERO;
        let mut disputed = Decimal::ZERO;
        let mut pending = Decimal::ZERO;
        for entry in self.observations.iter().filter(|e| e.reversed_by.is_none()) {
            if matches!(&entry.original.claim.effect,ClaimKind::CreditAllocation{note,..} if note.note_id==id)
            {
                recorded = add(
                    recorded,
                    amount(&entry.original.claim.requested_amount, true)?,
                )?;
                let rec = amount(&entry.decision.recognized_amount, false)?;
                recognized = add(recognized, rec)?;
                held = add(held, amount(&entry.decision.held_backed_amount, false)?)?;
                disputed = add(disputed, amount(&entry.decision.disputed_amount, false)?)?;
                if entry.pending {
                    pending = add(pending, rec)?;
                }
            }
        }
        Ok((recorded, recognized, held, disputed, pending))
    }
    pub fn available(&self, id: Uuid) -> Result<Decimal> {
        let note = self
            .notes
            .get(&id)
            .ok_or(CommercialError::NotFound("note not available locally"))?;
        let (_, used, held, _, _) = self.note_components(id)?;
        Ok(sub(sub(note.funding, used)?, held)?.max(Decimal::ZERO))
    }
    pub fn note_view(&self, id: Uuid, projection: Projection) -> Result<CreditNoteView> {
        let note = self
            .notes
            .get(&id)
            .ok_or(CommercialError::NotFound("note not available locally"))?;
        let (recorded, used, held, disputed, pending) = self.note_components(id)?;
        let key = note_resource(id);
        let blocked_cases = self.open_cases(&key);
        let spendable = if blocked_cases.is_empty() {
            self.available(id)?
        } else {
            Decimal::ZERO
        };
        Ok(CreditNoteView {
            issuance: note.issuance.clone(),
            number: note.promise.number.rendered_number.clone(),
            party_id: note.promise.customer_party_id,
            issued_amount: note.promise.amount.clone(),
            recorded_net_uses: text(recorded),
            recorded_balance: text(sub(amount(&note.promise.amount, true)?, recorded)?),
            recognized_funding: text(note.funding),
            recognized_uses: text(sub(used, pending)?),
            pending_local_uses: text(pending),
            held_amount: text(held),
            disputed_amount: text(add(
                disputed,
                sub(amount(&note.promise.amount, true)?, note.funding)?,
            )?),
            redeemable_amount: text(spendable),
            blocked_cases,
            guard: CreditGuard {
                note_id: id,
                commercial_basis_hash: self.head(&key)?,
            },
            projection,
        })
    }
    pub fn bill_view(
        &self,
        basis: FrozenBillBasis,
        projection: Projection,
    ) -> Result<BillBalanceView> {
        let mut money = Decimal::ZERO;
        let mut credit = Decimal::ZERO;
        let mut pending = Decimal::ZERO;
        let mut disputed = Decimal::ZERO;
        for e in self.observations.iter().filter(|e| e.reversed_by.is_none()) {
            let (bill, is_money) = match &e.original.claim.effect {
                ClaimKind::MoneyAllocation { bill, .. } => (bill, true),
                ClaimKind::CreditAllocation { bill, .. } => (bill, false),
                _ => continue,
            };
            if bill.bill != basis.bill {
                continue;
            }
            let recognized = amount(&e.decision.recognized_amount, false)?;
            if is_money {
                money = add(money, recognized)?;
            } else {
                credit = add(credit, recognized)?;
            }
            if e.pending {
                pending = add(pending, recognized)?;
            }
            disputed = add(disputed, amount(&e.decision.disputed_amount, false)?)?;
        }
        let key = bill_resource(&basis.bill);
        let due = sub(
            sub(
                sub(
                    amount(&basis.total, false)?,
                    amount(&basis.baseline_paid, false)?,
                )?,
                money,
            )?,
            credit,
        )?;
        require(
            due >= Decimal::ZERO,
            "bill completion changed below effective settlement coverage",
        )?;
        Ok(BillBalanceView {
            guard: BillGuard {
                current_revision: basis.current_revision,
                completed_revision: basis.completed_revision,
                revision_hash: basis.revision_hash.clone(),
                commercial_basis_hash: self.head(&key)?,
            },
            basis,
            later_money_paid: text(money),
            credit_applied: text(credit),
            pending_local_coverage: text(pending),
            disputed_amount: text(disputed),
            current_due: text(due),
            blocked_cases: self.open_cases(&key),
            projection,
        })
    }
    pub fn has_active_bill_evidence(&self, bill: &BillKey) -> bool {
        self.observations.iter().any(|e| {
            e.reversed_by.is_none()
                && match &e.original.claim.effect {
                    ClaimKind::MoneyAllocation { bill: b, .. }
                    | ClaimKind::CreditAllocation { bill: b, .. } => b.bill == *bill,
                    _ => false,
                }
        })
    }
}

pub(super) fn issuance(action: Uuid, p: &DocumentPromise) -> Result<IssuanceRef> {
    Ok(IssuanceRef {
        note_id: p.note_id,
        document_id: p.document_id,
        action_id: action,
        origin_revision: p.origin_revision,
        issuance_hash: content_hash(PROMISE_HASH_DOMAIN, p)?,
    })
}

pub(super) fn resources(a: &CommercialAction) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    match &a.request.command {
        CommercialCommand::RegisterCounter { binding } => {
            keys.insert(format!("counter:{}", binding.counter_id));
            keys.insert(format!(
                "counter-code:{}:{}",
                binding.authority_id, binding.code
            ));
        }
        CommercialCommand::SaveCreditDraft { capture, .. } => {
            keys.insert(format!("document:{}", capture.document_id));
        }
        _ => {}
    }
    for p in &a.issued_facts.documents {
        keys.insert(format!("document:{}", p.document_id));
        keys.insert(note_resource(p.note_id));
        keys.insert(format!("counter:{}", p.number.counter.counter_id));
        keys.insert(format!(
            "number:{}:{}",
            a.authority_id, p.number.rendered_number
        ));
    }
    for c in a
        .issued_facts
        .claims
        .iter()
        .chain(a.immutable_entries.iter().map(|e| &e.claim))
    {
        keys.insert(entry_resource(c.claim_id));
        match &c.effect {
            ClaimKind::MoneyAllocation { bill, .. } => {
                keys.insert(bill_resource(&bill.bill));
            }
            ClaimKind::CreditAllocation { bill, note } => {
                keys.insert(bill_resource(&bill.bill));
                keys.insert(note_resource(note.note_id));
            }
            ClaimKind::SettlementReversal { original_entry_id } => {
                keys.insert(entry_resource(*original_entry_id));
            }
            _ => {}
        }
    }
    keys
}

pub(super) fn evaluate(
    connection: &Connection,
    state: &State,
    a: &CommercialAction,
) -> Result<Evaluation> {
    let mut result = Evaluation {
        decisions: vec![],
        opened_cases: vec![],
        closed_cases: vec![],
    };
    let dependencies_ok = a
        .causal_ops
        .iter()
        .all(|p| state.actions.get(&p.action_id) == Some(&p.action_hash));
    if let CommercialCommand::RegisterCounter { binding } = &a.request.command {
        let conflict = state
            .counters
            .get(&binding.counter_id)
            .is_some_and(|(b, _)| b != binding)
            || state.counters.values().any(|(b, _)| {
                b.authority_id == binding.authority_id && b.code == binding.code && b != binding
            });
        if conflict {
            case(
                a,
                None,
                "counter_binding_collision",
                Decimal::ZERO,
                &mut result,
            )?;
        }
        return Ok(result);
    }
    let target_failure = if let CommercialCommand::SettleBill { .. } = &a.request.command {
        let basis = a
            .immutable_bills
            .first()
            .ok_or(CommercialError::Invalid("missing target basis"))?;
        match frozen_bill(connection, &basis.bill) {
            Err(CommercialError::NotFound(_)) => Some("target_missing"),
            Err(e) => return Err(e),
            Ok(current) if !same_completed(&current, basis) => Some("target_revision_mismatch"),
            Ok(current) => {
                let view = state.bill_view(current, Projection::Confirmed)?;
                let requested = a
                    .issued_facts
                    .claims
                    .iter()
                    .try_fold(Decimal::ZERO, |s, c| {
                        add(s, amount(&c.requested_amount, true)?)
                    })?;
                if requested > amount(&view.current_due, false)? {
                    Some("target_overcovered")
                } else {
                    None
                }
            }
        }
    } else {
        None
    };
    let mut reserved = BTreeMap::<Uuid, Decimal>::new();
    for claim in &a.issued_facts.claims {
        let requested = amount(&claim.requested_amount, true)?;
        let mut d = ClaimDecision {
            claim_id: claim.claim_id,
            recognized_amount: "0".into(),
            disputed_amount: "0".into(),
            held_backed_amount: "0".into(),
            capacity_excess_amount: "0".into(),
            withdrawn_amount: "0".into(),
            reason_codes: vec![],
            case_ids: vec![],
        };
        let mut reason = if dependencies_ok {
            None
        } else {
            Some("dependency_missing_or_changed")
        };
        let mut recognized = requested;
        let mut held = Decimal::ZERO;
        let mut excess = Decimal::ZERO;
        let mut withdrawn = Decimal::ZERO;
        match &claim.effect {
            ClaimKind::CreditFunding { promise: p } => {
                if !party_exists(connection, p.customer_party_id)? {
                    reason = Some("party_missing");
                }
                if state
                    .counters
                    .get(&p.number.counter.counter_id)
                    .map(|(b, _)| b)
                    != Some(&p.number.counter)
                {
                    reason = Some("counter_binding_missing_or_changed");
                }
                if state.notes.values().any(|n| {
                    n.promise.document_id == p.document_id || n.promise.note_id == p.note_id
                }) {
                    reason = Some("document_or_note_collision");
                }
                if state.notes.values().any(|n| {
                    n.promise.number.rendered_number == p.number.rendered_number
                        && n.promise.number.counter.authority_id == p.number.counter.authority_id
                }) {
                    reason = Some("number_collision");
                }
                if reason.is_some() {
                    recognized = Decimal::ZERO;
                    excess = requested;
                }
            }
            ClaimKind::MoneyAllocation { .. } => {
                reason = target_failure.or(reason);
                if state.entries.contains_key(&claim.claim_id) {
                    reason = Some("entry_identity_collision");
                }
                if reason.is_some() {
                    recognized = Decimal::ZERO;
                }
            }
            ClaimKind::CreditAllocation { bill, note } => {
                reason = target_failure.or(reason);
                if state.entries.contains_key(&claim.claim_id) {
                    reason = Some("entry_identity_collision");
                }
                let mut capacity = Decimal::ZERO;
                if let Some(n) = state.notes.get(&note.note_id) {
                    if n.issuance != *note {
                        reason = Some("issuance_identity_mismatch");
                    }
                    if bill.bill.kind != BillKind::Sale
                        || bill.party_id != Some(n.promise.customer_party_id)
                    {
                        reason = Some("wrong_party_or_side");
                    }
                    if !state.open_cases(&note_resource(note.note_id)).is_empty() {
                        reason = Some("note_blocked");
                    }
                    capacity = sub(
                        state.available(note.note_id)?,
                        reserved.get(&note.note_id).copied().unwrap_or_default(),
                    )?
                    .max(Decimal::ZERO);
                } else {
                    reason = Some("note_missing");
                }
                let backed = requested.min(capacity);
                excess = sub(requested, backed)?;
                if reason.is_some() {
                    recognized = Decimal::ZERO;
                    held = backed;
                } else {
                    recognized = backed;
                    if excess > Decimal::ZERO {
                        reason = Some("note_capacity_exceeded");
                    }
                }
                reserved.insert(
                    note.note_id,
                    add(
                        reserved.get(&note.note_id).copied().unwrap_or_default(),
                        add(recognized, held)?,
                    )?,
                );
            }
            ClaimKind::SettlementReversal { original_entry_id } => {
                if let Some(original) = state.entries.get(original_entry_id) {
                    let supplied = a
                        .immutable_entries
                        .iter()
                        .find(|e| e.claim.claim_id == *original_entry_id);
                    if supplied != Some(&original.original) {
                        reason = Some("reversal_original_mismatch");
                    }
                    if original.reversed_by.is_some() {
                        reason = Some("entry_already_reversed");
                    }
                    if reason.is_none() {
                        recognized = amount(&original.decision.recognized_amount, false)?;
                        withdrawn = sub(requested, recognized)?;
                        for (id, (case, closed)) in &state.cases {
                            if closed.is_none()
                                && case.action_id == original.original.action_id
                                && case.claim_id == Some(*original_entry_id)
                            {
                                result.closed_cases.push(*id);
                            }
                        }
                    } else {
                        recognized = Decimal::ZERO;
                    }
                } else {
                    reason = Some("reversal_original_missing");
                    recognized = Decimal::ZERO;
                }
            }
        }
        let disputed = sub(sub(requested, recognized)?, withdrawn)?;
        d.recognized_amount = text(recognized);
        d.disputed_amount = text(disputed);
        d.held_backed_amount = text(held);
        d.capacity_excess_amount = text(excess);
        d.withdrawn_amount = text(withdrawn);
        if let Some(reason) = reason {
            d.reason_codes.push(reason.into());
            d.case_ids.push(case(
                a,
                Some(claim.claim_id),
                reason,
                disputed,
                &mut result,
            )?);
        }
        result.decisions.push(d);
    }
    result.closed_cases.sort();
    result.closed_cases.dedup();
    Ok(result)
}

fn case(
    a: &CommercialAction,
    claim: Option<Uuid>,
    reason: &str,
    disputed: Decimal,
    result: &mut Evaluation,
) -> Result<Uuid> {
    let id = stable(
        a.action_id,
        &format!(
            "case:{}:{reason}",
            claim.map(|id| id.to_string()).unwrap_or_default()
        ),
    );
    let mut keys = resources(a);
    // Limit settlement exception blocks to the affected leg's bill/note/entry;
    // an unrelated note in the same mixed-tender command remains usable.
    if let Some(claim_id) = claim {
        if let Some(c) = a
            .issued_facts
            .claims
            .iter()
            .find(|c| c.claim_id == claim_id)
        {
            if let ClaimKind::CreditAllocation { bill, note } = &c.effect {
                keys = BTreeSet::from([
                    bill_resource(&bill.bill),
                    note_resource(note.note_id),
                    entry_resource(claim_id),
                ]);
            }
        }
    }
    result.opened_cases.push(CommercialCase {
        case_id: id,
        action_id: a.action_id,
        claim_id: claim,
        reason: reason.into(),
        resources: keys.into_iter().collect(),
        disputed_amount: text(disputed),
    });
    Ok(id)
}
pub(super) fn same_completed(a: &FrozenBillBasis, b: &FrozenBillBasis) -> bool {
    a.bill == b.bill
        && a.completed_revision == b.completed_revision
        && a.revision_hash == b.revision_hash
        && a.party_id == b.party_id
        && a.total == b.total
        && a.baseline_paid == b.baseline_paid
}
pub(super) fn party_exists(c: &Connection, id: Uuid) -> Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM parties WHERE id=?1",
        [id.to_string()],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}
