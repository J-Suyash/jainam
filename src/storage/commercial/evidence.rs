//! Local guards/allocation and deterministic request-to-evidence validation.
use super::engine::{issuance, party_exists};
use super::*;

pub(super) fn prepare_local(c: &Connection, s: &State, a: &mut CommercialAction) -> Result<()> {
    match a.request.command.clone() {
        CommercialCommand::RegisterCounter { binding } => {
            validate_binding(&binding)?;
            require(
                binding.authority_id == a.authority_id
                    && binding.issuer_instance_id
                        == a.recorded_context.installation.issuer_instance_id,
                "counter is bound to another installation",
            )?;
        }
        CommercialCommand::SaveCreditDraft {
            expected_revision,
            capture,
        }
        | CommercialCommand::IssueCredit {
            expected_revision,
            capture,
        } => {
            identity(capture.document_id)?;
            let existing:Option<(i64,Option<String>)>=c.query_row("SELECT current_revision,issued_action_id FROM commercial_draft_documents WHERE document_id=?1",[capture.document_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let actual = existing.as_ref().map(|v| v.0).unwrap_or(0);
            if actual != expected_revision {
                return Err(CommercialError::StaleRevision {
                    document_id: capture.document_id,
                    expected: expected_revision,
                    actual,
                });
            }
            require(
                existing.is_none_or(|v| v.1.is_none())
                    && !s
                        .notes
                        .values()
                        .any(|n| n.promise.document_id == capture.document_id),
                "issued credit document is not editable",
            )?;
            if let CommercialCommand::IssueCredit { .. } = &a.request.command {
                let party = capture
                    .customer_party_id
                    .ok_or(CommercialError::Invalid("named customer is required"))?;
                require(party_exists(c, party)?, "selected customer does not exist")?;
                let counter = capture
                    .counter_id
                    .ok_or(CommercialError::Invalid("registered counter is required"))?;
                let (binding, parent) = s
                    .counters
                    .get(&counter)
                    .ok_or(CommercialError::NotFound("counter not registered locally"))?;
                require(
                    binding.authority_id == a.authority_id
                        && binding.issuer_instance_id
                            == a.recorded_context.installation.issuer_instance_id,
                    "counter is bound to another installation",
                )?;
                require(
                    s.open_cases(&format!("counter:{counter}")).is_empty(),
                    "counter is blocked",
                )?;
                add_parent(s, a, *parent)?;
                let date = crate::purchase_date::parse_day_first(&capture.issue_date)
                    .map_err(|_| CommercialError::Invalid("valid issue date required"))?;
                let year = crate::sale_number::fiscal_period(date).start_year;
                let serial:i64=c.query_row("SELECT next_value FROM commercial_number_sequences WHERE counter_id=?1 AND fiscal_year_start=?2",params![counter.to_string(),year],|r|r.get(0)).optional()?.unwrap_or(1);
                require(
                    (1..=99999).contains(&serial),
                    "commercial number space exhausted",
                )?;
                let number = NumberClaim {
                    counter: binding.clone(),
                    fiscal_year_start: year,
                    serial: serial as u32,
                    rendered_number: rendered(binding, year, serial as u32),
                };
                // Registry and sequence commit in the same encompassing transaction.
                c.execute("INSERT INTO commercial_number_sequences(counter_id,fiscal_year_start,next_value) VALUES(?1,?2,?3)
                    ON CONFLICT(counter_id,fiscal_year_start) DO UPDATE SET next_value=excluded.next_value",params![counter.to_string(),year,serial+1])?;
                a.issued_facts.documents.push(promise(
                    a.action_id,
                    expected_revision,
                    &capture,
                    number,
                )?);
            }
        }
        CommercialCommand::SettleBill {
            bill,
            guard,
            tenders,
        } => {
            let basis = frozen_bill(c, &bill)?;
            let view = s.bill_view(basis.clone(), Projection::LocalEffective)?;
            if view.guard != guard {
                return Err(CommercialError::StaleResource(bill_resource(&bill)));
            }
            let mut sum = Decimal::ZERO;
            let mut notes = BTreeMap::<Uuid, Decimal>::new();
            for tender in &tenders {
                match tender {
                    SettlementTender::Money { amount: raw, .. } => {
                        sum = add(sum, amount(raw, true)?)?
                    }
                    SettlementTender::Credit {
                        note_id,
                        amount: raw,
                        guard,
                        ..
                    } => {
                        let view = s.note_view(*note_id, Projection::LocalEffective)?;
                        if view.guard != *guard {
                            return Err(CommercialError::StaleResource(note_resource(*note_id)));
                        }
                        if !view.blocked_cases.is_empty() {
                            return Err(CommercialError::Blocked(note_resource(*note_id)));
                        }
                        if bill.kind != BillKind::Sale || basis.party_id != Some(view.party_id) {
                            return Err(CommercialError::WrongPartyOrSide);
                        }
                        let value = amount(raw, true)?;
                        sum = add(sum, value)?;
                        notes.insert(
                            *note_id,
                            add(notes.get(note_id).copied().unwrap_or_default(), value)?,
                        );
                    }
                }
            }
            if sum > amount(&view.current_due, false)? {
                return Err(CommercialError::BillOvercovered {
                    requested: text(sum),
                    due: view.current_due,
                });
            }
            for (id, requested) in notes {
                let available = s.available(id)?;
                if requested > available {
                    return Err(CommercialError::InsufficientCredit {
                        note_id: id,
                        requested: text(requested),
                        available: text(available),
                    });
                }
                let note = s
                    .notes
                    .get(&id)
                    .ok_or(CommercialError::NotFound("note not available locally"))?;
                a.immutable_notes.push(note.issuance.clone());
                add_parent(s, a, note.issuance.action_id)?;
            }
            a.immutable_bills.push(basis);
        }
        CommercialCommand::ReverseSettlement {
            entry_ids,
            expected_resources,
            money_reversal_confirmed,
            ..
        } => {
            let mut keys = BTreeSet::new();
            for id in entry_ids {
                let entry = s.entries.get(&id).ok_or(CommercialError::NotFound(
                    "settlement entry not available locally",
                ))?;
                if entry.reversed_by.is_some() {
                    return Err(CommercialError::AlreadyReversed(id));
                }
                if entry.original.money.is_some() {
                    require(
                        money_reversal_confirmed,
                        "actual money reversal must be acknowledged",
                    )?;
                }
                keys.insert(entry_resource(id));
                match &entry.original.claim.effect {
                    ClaimKind::MoneyAllocation { bill, .. } => {
                        keys.insert(bill_resource(&bill.bill));
                    }
                    ClaimKind::CreditAllocation { bill, note } => {
                        keys.insert(bill_resource(&bill.bill));
                        keys.insert(note_resource(note.note_id));
                    }
                    _ => {
                        return Err(CommercialError::Invalid(
                            "only settlement entries can be reversed",
                        ));
                    }
                }
                a.immutable_entries.push(entry.original.clone());
                add_parent(s, a, entry.original.action_id)?;
            }
            let witnesses = expected_resources
                .iter()
                .map(|r| (r.key.clone(), r.basis_hash.clone()))
                .collect::<BTreeMap<_, _>>();
            require(
                witnesses.len() == expected_resources.len() && witnesses.len() == keys.len(),
                "exact reversal resource witnesses required",
            )?;
            for key in keys {
                if witnesses.get(&key) != Some(&s.head(&key)?) {
                    return Err(CommercialError::StaleResource(key));
                }
            }
        }
    }
    a.causal_ops.sort_by_key(|p| p.action_id);
    Ok(())
}

fn add_parent(s: &State, a: &mut CommercialAction, id: Uuid) -> Result<()> {
    if !a.causal_ops.iter().any(|p| p.action_id == id) {
        a.causal_ops.push(CausalOperation {
            action_id: id,
            action_hash: s
                .actions
                .get(&id)
                .ok_or(CommercialError::Corrupt("missing commercial parent hash"))?
                .clone(),
        });
    }
    Ok(())
}

pub(super) fn derive(a: &CommercialAction) -> Result<(IssuedFacts, LocalResult)> {
    let mut facts = IssuedFacts::default();
    let result = match &a.request.command {
        CommercialCommand::RegisterCounter { binding } => {
            validate_binding(binding)?;
            require(
                binding.authority_id == a.authority_id
                    && binding.issuer_instance_id
                        == a.recorded_context.installation.issuer_instance_id,
                "counter installation mismatch",
            )?;
            no_refs(a)?;
            LocalResult::CounterRegistered {
                binding: binding.clone(),
            }
        }
        CommercialCommand::SaveCreditDraft {
            expected_revision,
            capture,
        } => {
            identity(capture.document_id)?;
            require(*expected_revision >= 0, "negative draft revision")?;
            no_refs(a)?;
            LocalResult::CreditDraftSaved {
                document_id: capture.document_id,
                revision: expected_revision
                    .checked_add(1)
                    .ok_or(CommercialError::Invalid("draft revision exhausted"))?,
            }
        }
        CommercialCommand::IssueCredit {
            expected_revision,
            capture,
        } => {
            require(
                a.immutable_bills.is_empty()
                    && a.immutable_notes.is_empty()
                    && a.immutable_entries.is_empty(),
                "unexpected issuance references",
            )?;
            let number = a
                .issued_facts
                .documents
                .first()
                .ok_or(CommercialError::Invalid("missing number claim"))?
                .number
                .clone();
            let p = promise(a.action_id, *expected_revision, capture, number)?;
            require(
                p.number.counter.authority_id == a.authority_id
                    && p.number.counter.issuer_instance_id
                        == a.recorded_context.installation.issuer_instance_id,
                "issuance counter installation mismatch",
            )?;
            let reference = issuance(a.action_id, &p)?;
            facts.documents.push(p.clone());
            facts.claims.push(CommercialClaim {
                claim_id: stable(a.action_id, "credit-funding"),
                requested_amount: p.amount.clone(),
                effect: ClaimKind::CreditFunding { promise: p.clone() },
            });
            LocalResult::CreditIssued {
                issuance: reference,
                number: p.number.rendered_number,
                amount: p.amount,
            }
        }
        CommercialCommand::SettleBill {
            bill,
            guard,
            tenders,
        } => {
            require(
                !tenders.is_empty() && tenders.len() <= 128,
                "settlement requires 1 to 128 tenders",
            )?;
            require(
                a.immutable_bills.len() == 1 && a.immutable_entries.is_empty(),
                "unexpected settlement references",
            )?;
            let basis = &a.immutable_bills[0];
            require(
                basis.bill == *bill
                    && basis.current_revision == guard.current_revision
                    && basis.completed_revision == guard.completed_revision
                    && basis.revision_hash == guard.revision_hash,
                "target request/basis mismatch",
            )?;
            validate_basis(basis)?;
            let mut ids = BTreeSet::new();
            let mut selected = BTreeSet::new();
            let mut sum = Decimal::ZERO;
            for tender in tenders {
                let (id, raw, effect) = match tender {
                    SettlementTender::Money {
                        entry_id,
                        method,
                        amount: raw,
                        reference,
                    } => {
                        let id = stable(a.action_id, &format!("money:{entry_id}"));
                        facts.money.push(MoneyFact {
                            fact_id: id,
                            entry_id: *entry_id,
                            direction: if bill.kind == BillKind::Sale {
                                MoneyDirection::In
                            } else {
                                MoneyDirection::Out
                            },
                            amount: text(amount(raw, true)?),
                            method: *method,
                            reference: reference.clone(),
                            party_id: basis.party_id,
                            compensates_fact_id: None,
                        });
                        (
                            *entry_id,
                            raw,
                            ClaimKind::MoneyAllocation {
                                bill: basis.clone(),
                                money_fact_id: id,
                            },
                        )
                    }
                    SettlementTender::Credit {
                        entry_id,
                        note_id,
                        amount: raw,
                        guard,
                    } => {
                        require(guard.note_id == *note_id, "credit guard identity mismatch")?;
                        let note = a
                            .immutable_notes
                            .iter()
                            .find(|n| n.note_id == *note_id)
                            .ok_or(CommercialError::Invalid("missing immutable note reference"))?;
                        validate_note_ref(note)?;
                        require(
                            a.causal_ops.iter().any(|p| p.action_id == note.action_id),
                            "note issuance dependency required",
                        )?;
                        selected.insert(*note_id);
                        (
                            *entry_id,
                            raw,
                            ClaimKind::CreditAllocation {
                                bill: basis.clone(),
                                note: note.clone(),
                            },
                        )
                    }
                };
                identity(id)?;
                require(ids.insert(id), "duplicate settlement entry")?;
                let value = amount(raw, true)?;
                sum = add(sum, value)?;
                facts.claims.push(CommercialClaim {
                    claim_id: id,
                    requested_amount: text(value),
                    effect,
                });
            }
            require(
                a.immutable_notes.len() == selected.len(),
                "extra or repeated note references",
            )?;
            LocalResult::BillSettled {
                entry_ids: tenders
                    .iter()
                    .map(|t| match t {
                        SettlementTender::Money { entry_id, .. }
                        | SettlementTender::Credit { entry_id, .. } => *entry_id,
                    })
                    .collect(),
                requested_amount: text(sum),
            }
        }
        CommercialCommand::ReverseSettlement {
            entry_ids,
            reason,
            money_reversal_confirmed,
            ..
        } => {
            require(
                !entry_ids.is_empty() && entry_ids.len() <= 128 && !reason.trim().is_empty(),
                "reversal entries and reason required",
            )?;
            require(
                a.immutable_entries.len() == entry_ids.len()
                    && a.immutable_bills.is_empty()
                    && a.immutable_notes.is_empty(),
                "unexpected reversal references",
            )?;
            let mut ids = BTreeSet::new();
            for (id, original) in entry_ids.iter().zip(&a.immutable_entries) {
                identity(*id)?;
                require(
                    ids.insert(*id) && original.claim.claim_id == *id,
                    "duplicate or mismatched reversal entry",
                )?;
                hash(&original.action_hash)?;
                require(
                    a.causal_ops.iter().any(|p| {
                        p.action_id == original.action_id && p.action_hash == original.action_hash
                    }),
                    "original settlement dependency required",
                )?;
                match &original.claim.effect {
                    ClaimKind::MoneyAllocation {
                        bill,
                        money_fact_id,
                    } => {
                        let m = original
                            .money
                            .as_ref()
                            .ok_or(CommercialError::Invalid("missing original money evidence"))?;
                        require(
                            *money_reversal_confirmed
                                && m.fact_id == *money_fact_id
                                && m.entry_id == *id
                                && m.amount == original.claim.requested_amount
                                && m.compensates_fact_id.is_none()
                                && m.party_id == bill.party_id
                                && m.direction
                                    == if bill.bill.kind == BillKind::Sale {
                                        MoneyDirection::In
                                    } else {
                                        MoneyDirection::Out
                                    },
                            "invalid actual-money reversal evidence",
                        )?;
                        facts.money.push(MoneyFact {
                            fact_id: stable(a.action_id, &format!("money-reversal:{id}")),
                            entry_id: stable(a.action_id, &format!("reversal:{id}")),
                            direction: if m.direction == MoneyDirection::In {
                                MoneyDirection::Out
                            } else {
                                MoneyDirection::In
                            },
                            amount: m.amount.clone(),
                            method: m.method,
                            reference: m.reference.clone(),
                            party_id: m.party_id,
                            compensates_fact_id: Some(m.fact_id),
                        });
                    }
                    ClaimKind::CreditAllocation { .. } => require(
                        original.money.is_none(),
                        "credit reversal cannot invent money",
                    )?,
                    _ => {
                        return Err(CommercialError::Invalid(
                            "only whole settlement entries can be reversed",
                        ));
                    }
                }
                let value = amount(&original.claim.requested_amount, true)?;
                facts.claims.push(CommercialClaim {
                    claim_id: stable(a.action_id, &format!("reversal:{id}")),
                    requested_amount: text(value),
                    effect: ClaimKind::SettlementReversal {
                        original_entry_id: *id,
                    },
                });
            }
            LocalResult::SettlementReversed {
                entry_ids: entry_ids.clone(),
            }
        }
    };
    Ok((facts, result))
}

pub(super) fn validate_action(a: &CommercialAction) -> Result<()> {
    identity(a.action_id)?;
    identity(a.authority_id)?;
    identity(a.recorded_context.installation.issuer_instance_id)?;
    require(
        a.schema == ACTION_SCHEMA
            && a.request.context.command_id == a.action_id
            && a.local_receipt.command_id == a.action_id
            && a.authority_id == a.recorded_context.installation.authority_id
            && a.raw_request_canonical == canonical(&a.request)?
            && a.recorded_context.authentication_evidence == "recorded_only"
            && a.local_receipt.local_sequence > 0
            && a.local_receipt.recorded_at_ms == a.recorded_context.installation.recorded_at_ms
            && a.local_receipt.recorded_at_ms >= 0
            && a.local_receipt.attribution == a.recorded_context.attribution,
        "invalid commercial envelope identity",
    )?;
    let actor = &a.request.context.attribution;
    let recorded = &a.recorded_context.attribution;
    require(
        actor.user_id == recorded.user_id
            && actor.device_id == recorded.device_id
            && actor
                .client_ip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                == recorded.client_ip.as_deref(),
        "recorded performer mismatch",
    )?;
    let mut parents = BTreeSet::new();
    for p in &a.causal_ops {
        identity(p.action_id)?;
        hash(&p.action_hash)?;
        require(
            p.action_id != a.action_id && parents.insert(p.action_id),
            "invalid causal dependencies",
        )?;
    }
    let mut witnessed = BTreeSet::new();
    for r in &a.observed_resources {
        hash(&r.basis_hash)?;
        require(witnessed.insert(r.key.clone()), "repeated resource witness")?;
    }
    require(witnessed == resources(a), "incomplete resource witnesses")?;
    let (facts, result) = derive(a)?;
    require(
        facts == a.issued_facts && result == a.local_receipt.result,
        "request, facts and original receipt disagree",
    )?;
    // Bound local/wire preflight before offering a successful command. This is
    // stricter than transport's overall frame limit, not a bypass for imports.
    require(
        canonical(a)?.len() <= 1_000_000,
        "commercial envelope too large",
    )
}

fn no_refs(a: &CommercialAction) -> Result<()> {
    require(
        a.immutable_bills.is_empty()
            && a.immutable_notes.is_empty()
            && a.immutable_entries.is_empty(),
        "unexpected immutable references",
    )
}
fn validate_binding(b: &CounterBinding) -> Result<()> {
    identity(b.counter_id)?;
    identity(b.authority_id)?;
    identity(b.issuer_instance_id)?;
    require(
        !b.code.is_empty()
            && b.code.len() <= 12
            && b.code
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && !b.display_name.trim().is_empty(),
        "counter code must be uppercase letters/digits",
    )
}
fn rendered(b: &CounterBinding, year: i32, serial: u32) -> String {
    format!(
        "CN/{}/{:02}-{:02}/{serial:05}",
        b.code,
        year.rem_euclid(100),
        (year + 1).rem_euclid(100)
    )
}
fn promise(
    action: Uuid,
    expected: i64,
    c: &CreditCapture,
    n: NumberClaim,
) -> Result<DocumentPromise> {
    identity(c.document_id)?;
    require(expected >= 0, "negative issue revision")?;
    validate_binding(&n.counter)?;
    let party = c
        .customer_party_id
        .ok_or(CommercialError::Invalid("named customer required"))?;
    identity(party)?;
    let date = crate::purchase_date::parse_day_first(&c.issue_date)
        .map_err(|_| CommercialError::Invalid("valid issue date required"))?;
    require(
        c.counter_id == Some(n.counter.counter_id)
            && n.fiscal_year_start == crate::sale_number::fiscal_period(date).start_year
            && (1..=99999).contains(&n.serial)
            && n.rendered_number == rendered(&n.counter, n.fiscal_year_start, n.serial)
            && !c.reason.trim().is_empty(),
        "invalid issue number/date/reason",
    )?;
    Ok(DocumentPromise {
        document_id: c.document_id,
        note_id: stable(action, "customer-note"),
        origin_revision: expected
            .checked_add(1)
            .ok_or(CommercialError::Invalid("issue revision exhausted"))?,
        customer_party_id: party,
        amount: text(amount(&c.amount, true)?),
        issue_date: c.issue_date.trim().into(),
        reason: c.reason.trim().into(),
        number: n,
    })
}
fn validate_note_ref(n: &IssuanceRef) -> Result<()> {
    identity(n.note_id)?;
    identity(n.document_id)?;
    identity(n.action_id)?;
    hash(&n.issuance_hash)?;
    require(n.origin_revision > 0, "invalid origin revision")
}
fn validate_basis(b: &FrozenBillBasis) -> Result<()> {
    identity(b.bill.document_id)?;
    hash(&b.revision_hash)?;
    require(
        b.completed_revision > 0
            && b.current_revision >= b.completed_revision
            && amount(&b.total, false)? >= amount(&b.baseline_paid, false)?,
        "invalid immutable bill basis",
    )
}
fn hash(h: &str) -> Result<()> {
    require(
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid commercial content hash",
    )
}
