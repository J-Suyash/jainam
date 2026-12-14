//! Pure synthetic return-history and valuation tests. No database or UI.
use jainam_inventory::returns::*;
use rust_decimal::Decimal;
use uuid::Uuid;

fn d(raw: &str) -> Decimal {
    Decimal::from_str_exact(raw).unwrap()
}
fn line(seq: u64, quantity: &str, total: &str) -> FrozenSourceLine {
    FrozenSourceLine {
        line_id: Uuid::new_v4(),
        item_id: Uuid::new_v4(),
        seq,
        quantity: quantity.into(),
        amounts: FrozenLineAmounts::Sale {
            discounted_total: total.into(),
        },
    }
}
fn purchase(quantity: &str, net: &str, cgst: &str, sgst: &str, igst: &str) -> FrozenSourceLine {
    FrozenSourceLine {
        amounts: FrozenLineAmounts::Purchase {
            net_total: net.into(),
            tax: PurchaseTaxAmounts {
                cgst: cgst.into(),
                sgst: sgst.into(),
                igst: igst.into(),
            },
        },
        ..line(1, quantity, "0")
    }
}
fn source(lines: Vec<FrozenSourceLine>, payable: &str) -> FrozenReturnSource {
    FrozenReturnSource {
        source: SourceBillRef {
            kind: BillKind::Sale,
            document_id: Uuid::new_v4(),
            completed_revision: 7,
        },
        lines,
        bill_discount: "0".into(),
        freight: "0".into(),
        roundoff: "0".into(),
        precision_adjustment: "0".into(),
        payable: payable.into(),
    }
}
fn selection(source: &FrozenReturnSource, index: usize, quantity: &str) -> ReturnSelection {
    ReturnSelection {
        selection_id: Uuid::new_v4(),
        source: SourceLineRef {
            source: source.source.clone(),
            line_id: source.lines[index].line_id,
        },
        quantity: quantity.into(),
    }
}
fn issued(valuation: ReturnValuationSnapshot) -> PriorReturn {
    PriorReturn::Issued {
        return_id: Uuid::new_v4(),
        valuation: Box::new(valuation),
    }
}
fn assert_amounts(a: &ReturnAmounts, gross: &str, discount: &str, rounding: &str, value: &str) {
    assert_eq!(d(&a.discounted_goods), d(gross));
    assert_eq!(d(&a.bill_discount), d(discount));
    assert_eq!(d(&a.rounding), d(rounding));
    assert_eq!(d(&a.value), d(value));
    assert_eq!(
        d(&a.discounted_goods) - d(&a.bill_discount) + d(&a.rounding),
        d(&a.value)
    );
}

#[test]
fn bill_rounding_only_reaches_the_final_return_not_each_partial_unit() {
    let mut s = source(vec![line(1, "2", "10.5")], "11");
    s.roundoff = "0.5".into();
    let first = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    assert_amounts(&first.totals, "5.25", "0", "0", "5.25");
    let second = value_return(&s, &[issued(first)], &[selection(&s, 0, "1")]).unwrap();
    assert_amounts(&second.totals, "5.25", "0", "0.5", "5.75");
    assert_amounts(&second.state_after[0].amounts, "10.5", "0", "0.5", "11");
}

#[test]
fn several_selected_lines_round_once_at_the_return_boundary() {
    let s = source(vec![line(1, "2", "2.01"), line(2, "2", "2.01")], "4.02");
    let first = value_return(&s, &[], &[selection(&s, 0, "1"), selection(&s, 1, "1")]).unwrap();
    assert_eq!(first.totals.value, "2.01");
    assert_eq!(
        first
            .lines
            .iter()
            .map(|line| d(&line.amounts.value))
            .sum::<Decimal>(),
        d("2.01")
    );
    assert!(first.lines.iter().any(|line| line.amounts.value == "1"));
    let second = value_return(
        &s,
        &[issued(first)],
        &[selection(&s, 0, "1"), selection(&s, 1, "1")],
    )
    .unwrap();
    assert_amounts(&second.totals, "2.01", "0", "0", "2.01");
}

#[test]
fn original_discounted_prices_and_proportional_bill_discount_exclude_freight() {
    let mut s = source(vec![line(1, "2", "300"), line(2, "1", "100")], "385");
    s.bill_discount = "40".into();
    s.freight = "25".into();
    let before = s.clone();
    let result = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    assert_eq!(s, before);
    assert_amounts(&result.totals, "150", "15", "0", "135");
    assert_eq!(result.totals.purchase_net, None);
    assert_eq!(result.totals.purchase_tax, None);
    assert_eq!(result.goods_refund_budget, "360");
    assert_eq!(result.state_after[1].returned_quantity, "0");
}

#[test]
fn discount_division_residual_is_assigned_only_to_final_saved_sequence_line() {
    let mut s = source(
        vec![
            line(1, "1", "1000"),
            line(2, "1", "1000"),
            line(3, "1", "1000"),
        ],
        "2999",
    );
    s.bill_discount = "1".into();
    let bases = return_line_bases(&s).unwrap();
    assert_eq!(
        bases[0].amounts.bill_discount,
        bases[1].amounts.bill_discount
    );
    assert_ne!(
        bases[1].amounts.bill_discount,
        bases[2].amounts.bill_discount
    );
    assert_eq!(
        bases
            .iter()
            .map(|line| d(&line.amounts.bill_discount))
            .sum::<Decimal>(),
        d("1")
    );
    let selected = vec![
        selection(&s, 0, "1"),
        selection(&s, 1, "1"),
        selection(&s, 2, "1"),
    ];
    let full = value_return(&s, &[], &selected).unwrap();
    assert_amounts(&full.totals, "3000", "1", "0", "2999");
    let mut reordered = s.clone();
    reordered.lines.reverse();
    assert_eq!(value_return(&reordered, &[], &selected).unwrap(), full);
}

#[test]
fn fractional_returns_preserve_original_components_and_last_roundoff_exactly() {
    let mut s = source(vec![line(1, "0.3", "1.005")], "8");
    s.freight = "7".into();
    s.roundoff = "-0.005".into();
    let mut history = vec![];
    let mut values = vec![];
    for _ in 0..3 {
        let result = value_return(&s, &history, &[selection(&s, 0, "0.1")]).unwrap();
        values.push(result.totals.value.clone());
        history.push(issued(result));
    }
    assert_eq!(values, ["0.34", "0.33", "0.33"]);
    if let PriorReturn::Issued { valuation, .. } = history.last().unwrap() {
        assert_amounts(
            &valuation.state_after[0].amounts,
            "1.005",
            "0",
            "-0.005",
            "1",
        );
    }
    assert!(
        matches!(value_return(&s, &history, &[selection(&s, 0, "0.1")]), Err(ReturnError::OverReturn { remaining, .. }) if remaining == "0")
    );
}

#[test]
fn reverse_first_return_keeps_surviving_actual_money_and_components() {
    let s = source(vec![line(1, "3", "1")], "1");
    let first = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    assert_eq!(first.totals.value, "0.33");
    let first_id = Uuid::new_v4();
    let mut history = vec![PriorReturn::Issued {
        return_id: first_id,
        valuation: Box::new(first.clone()),
    }];
    let second = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    assert_eq!(second.totals.value, "0.34");
    let surviving = second.totals.clone();
    history.push(issued(second));
    history.push(PriorReturn::Reversed {
        reversal_id: Uuid::new_v4(),
        return_id: first_id,
    });
    let third = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    assert_eq!(third.totals.value, "0.33");
    assert_eq!(
        d(&third.state_after[0].amounts.value),
        d(&surviving.value) + d(&third.totals.value)
    );
    assert_eq!(
        d(&third.state_after[0].amounts.discounted_goods),
        d(&surviving.discounted_goods) + d(&third.totals.discounted_goods)
    );
    assert_eq!(
        d(&third.state_after[0].amounts.rounding),
        d(&surviving.rounding) + d(&third.totals.rounding)
    );
    assert_eq!(third.state_after[0].returned_quantity, "2");
    history.push(issued(third));
    let final_part = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    assert_amounts(&final_part.state_after[0].amounts, "1", "0", "0", "1");
}

#[test]
fn purchase_return_reversal_preserves_each_original_tax_component_not_quantity_inference() {
    let mut s = source(vec![purchase("3", "1", "0.05", "0.05", "0")], "1");
    s.source.kind = BillKind::Purchase;
    s.bill_discount = "0.1".into();
    let first = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    let id = Uuid::new_v4();
    let mut history = vec![PriorReturn::Issued {
        return_id: id,
        valuation: Box::new(first),
    }];
    let second = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    let second_tax = second.totals.purchase_tax.clone().unwrap();
    history.push(issued(second));
    history.push(PriorReturn::Reversed {
        reversal_id: Uuid::new_v4(),
        return_id: id,
    });
    let third = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    let third_tax = third.totals.purchase_tax.clone().unwrap();
    let after_tax = third.state_after[0].amounts.purchase_tax.clone().unwrap();
    assert_eq!(d(&after_tax.cgst), d(&second_tax.cgst) + d(&third_tax.cgst));
    assert_eq!(d(&after_tax.sgst), d(&second_tax.sgst) + d(&third_tax.sgst));
    history.push(issued(third));
    let final_part = value_return(&s, &history, &[selection(&s, 0, "1")]).unwrap();
    let after = &final_part.state_after[0].amounts;
    assert_amounts(after, "1.1", "0.1", "0", "1");
    assert_eq!(after.purchase_net.as_deref(), Some("1"));
    assert_eq!(
        after.purchase_tax,
        Some(PurchaseTaxAmounts {
            cgst: "0.05".into(),
            sgst: "0.05".into(),
            igst: "0".into()
        })
    );
}

#[test]
fn tiny_quantities_do_not_round_tax_in_an_intermediate_multiplication() {
    let mut s = source(
        vec![purchase(
            "0.00000000000000000000000002",
            "0.14",
            "0.014",
            "0.014",
            "0",
        )],
        "0.17",
    );
    s.source.kind = BillKind::Purchase;
    s.precision_adjustment = "0.002".into();
    let result =
        value_return(&s, &[], &[selection(&s, 0, "0.00000000000000000000000001")]).unwrap();
    assert_eq!(result.totals.purchase_net.as_deref(), Some("0.07"));
    assert_eq!(
        result.totals.purchase_tax,
        Some(PurchaseTaxAmounts {
            cgst: "0.007".into(),
            sgst: "0.007".into(),
            igst: "0".into()
        })
    );
    assert_amounts(&result.totals, "0.084", "0", "-0.004", "0.08");
}

#[test]
fn integrated_tax_is_original_frozen_tax_and_discount_is_a_separate_adjustment() {
    let mut s = source(vec![purchase("2", "300", "0", "0", "54")], "328.6");
    s.source.kind = BillKind::Purchase;
    s.bill_discount = "35.4".into();
    s.freight = "10".into();
    let result = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    assert_amounts(&result.totals, "177", "17.7", "0", "159.3");
    assert_eq!(result.totals.purchase_tax.unwrap().igst, "27");
}

#[test]
fn tampered_prior_money_quantity_and_tax_never_become_trusted_just_because_nonnegative() {
    let s = source(vec![line(1, "3", "1")], "1");
    let original = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    for field in 0..5 {
        let mut bad = original.clone();
        match field {
            0 => bad.totals.value = "0.34".into(),
            1 => bad.lines[0].quantity = "2".into(),
            2 => bad.state_after[0].amounts.rounding = "0".into(),
            3 => bad.totals.purchase_net = Some("1".into()),
            4 => bad.policy_version += 1,
            _ => unreachable!(),
        }
        assert!(matches!(
            value_return(&s, &[issued(bad)], &[selection(&s, 0, "1")]),
            Err(ReturnError::InvalidHistory { .. })
        ));
    }
}

#[test]
fn history_requires_unique_event_identity_and_one_reversal_of_an_earlier_issuance() {
    let s = source(vec![line(1, "2", "10")], "10");
    let first = value_return(&s, &[], &[selection(&s, 0, "1")]).unwrap();
    let id = Uuid::new_v4();
    let event = PriorReturn::Issued {
        return_id: id,
        valuation: Box::new(first),
    };
    assert_eq!(
        value_return(
            &s,
            &[event.clone(), event.clone()],
            &[selection(&s, 0, "0.1")]
        ),
        Err(ReturnError::DuplicatePriorReturn(id))
    );
    let reverse = PriorReturn::Reversed {
        reversal_id: Uuid::new_v4(),
        return_id: id,
    };
    assert!(matches!(
        value_return(&s, &[reverse.clone()], &[selection(&s, 0, "1")]),
        Err(ReturnError::InvalidHistory { .. })
    ));
    let again = PriorReturn::Reversed {
        reversal_id: Uuid::new_v4(),
        return_id: id,
    };
    assert!(matches!(
        value_return(&s, &[event, reverse, again], &[selection(&s, 0, "1")]),
        Err(ReturnError::InvalidHistory { .. })
    ));
}

#[test]
fn reversing_a_return_does_not_release_its_historical_selection_identity() {
    let s = source(vec![line(1, "2", "10")], "10");
    let selected = selection(&s, 0, "1");
    let original = value_return(&s, &[], &[selected.clone()]).unwrap();
    let id = Uuid::new_v4();
    let history = vec![
        PriorReturn::Issued {
            return_id: id,
            valuation: Box::new(original),
        },
        PriorReturn::Reversed {
            reversal_id: Uuid::new_v4(),
            return_id: id,
        },
    ];
    assert_eq!(
        value_return(&s, &history, &[selected.clone()]),
        Err(ReturnError::DuplicateSelection(selected.selection_id))
    );
    assert_eq!(
        value_return(&s, &history, &[selection(&s, 0, "2")])
            .unwrap()
            .totals
            .value,
        "10"
    );
}

#[test]
fn selections_pin_kind_document_completed_revision_and_line() {
    let s = source(vec![line(1, "1", "10")], "10");
    for changed in 0..4 {
        let mut selected = selection(&s, 0, "0.5");
        match changed {
            0 => selected.source.source.kind = BillKind::Purchase,
            1 => selected.source.source.document_id = Uuid::new_v4(),
            2 => selected.source.source.completed_revision += 1,
            3 => selected.source.line_id = Uuid::new_v4(),
            _ => unreachable!(),
        }
        assert!(matches!(
            value_return(&s, &[], &[selected]),
            Err(ReturnError::SourceMismatch { .. }) | Err(ReturnError::UnknownSourceLine(_))
        ));
    }
}

#[test]
fn repeated_source_selections_share_quantity_limit_and_round_only_one_return_total() {
    let s = source(vec![line(1, "3", "1")], "1");
    let selected = vec![
        selection(&s, 0, "1"),
        selection(&s, 0, "1"),
        selection(&s, 0, "1"),
    ];
    let result = value_return(&s, &[], &selected).unwrap();
    assert_eq!(result.totals.value, "1");
    assert_eq!(
        result
            .lines
            .iter()
            .map(|line| line.amounts.value.as_str())
            .collect::<Vec<_>>(),
        ["0.33", "0.34", "0.33"]
    );
    assert!(
        matches!(value_return(&s, &[], &[selection(&s, 0, "2"), selection(&s, 0, "2")]), Err(ReturnError::OverReturn { requested, remaining, .. }) if requested == "4" && remaining == "3")
    );
    let duplicate = selected[0].clone();
    assert_eq!(
        value_return(&s, &[], &[duplicate.clone(), duplicate.clone()]),
        Err(ReturnError::DuplicateSelection(duplicate.selection_id))
    );
    let past = issued(value_return(&s, &[], &[duplicate.clone()]).unwrap());
    assert_eq!(
        value_return(&s, &[past], &[duplicate.clone()]),
        Err(ReturnError::DuplicateSelection(duplicate.selection_id))
    );
}

#[test]
fn same_item_on_distinct_frozen_rate_lines_is_not_conflated_by_catalog_identity() {
    let mut a = line(8, "2", "50");
    let b = line(2, "2", "20");
    a.item_id = b.item_id;
    let s = source(vec![a, b], "70");
    let result = value_return(&s, &[], &[selection(&s, 0, "1"), selection(&s, 1, "1")]).unwrap();
    assert_eq!(result.lines[0].amounts.value, "25");
    assert_eq!(result.lines[1].amounts.value, "10");
    assert_eq!(result.line_bases[0].source.line_id, s.lines[1].line_id);
}

#[test]
fn zero_and_fully_discounted_goods_consume_quantity_without_invented_money() {
    let mut s = source(vec![line(1, "1", "0"), line(2, "2", "0")], "12");
    s.freight = "12".into();
    let zero = value_return(&s, &[], &[selection(&s, 0, "1"), selection(&s, 1, "0.5")]).unwrap();
    assert_amounts(&zero.totals, "0", "0", "0", "0");
    assert_eq!(zero.state_after[0].returned_quantity, "1");
    let mut discounted = source(vec![line(1, "1", "30"), line(2, "1", "70")], "5");
    discounted.bill_discount = "100".into();
    discounted.freight = "5".into();
    let result = value_return(
        &discounted,
        &[],
        &[
            selection(&discounted, 0, "1"),
            selection(&discounted, 1, "0.5"),
        ],
    )
    .unwrap();
    assert_amounts(&result.totals, "65", "65", "0", "0");
}

#[test]
fn negative_roundoff_that_cannot_fit_a_partial_return_is_explicitly_deferred() {
    let mut s = source(vec![line(1, "2", "1")], "0");
    s.roundoff = "-1".into();
    assert_eq!(
        value_return(&s, &[], &[selection(&s, 0, "1")]),
        Err(ReturnError::ResidualAllocationUnsupported)
    );
    let full = value_return(&s, &[], &[selection(&s, 0, "2")]).unwrap();
    assert_amounts(&full.totals, "1", "0", "-1", "0");
    let mut s = source(vec![line(1, "10", "10.49")], "10");
    s.roundoff = "-0.49".into();
    assert_eq!(
        value_return(&s, &[], &[selection(&s, 0, "9.9")]),
        Err(ReturnError::ResidualAllocationUnsupported)
    );
}

#[test]
fn deferred_source_policy_errors_never_silently_cap_or_reprice() {
    let mut s = source(vec![line(1, "1", "10")], "9");
    s.freight = "-1".into();
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::NegativeFreightUnsupported)
    );
    let mut s = source(vec![line(1, "1", "1")], "4");
    s.freight = "5".into();
    s.roundoff = "-2".into();
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::NegativeRefundBudgetUnsupported)
    );
    let mut s = source(vec![line(1, "1", "0.999")], "2");
    s.freight = "1.001".into();
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::FractionalPaiseRefundBudgetUnsupported)
    );
    let mut s = source(vec![line(1, "1", "0")], "0.01");
    s.roundoff = "0.01".into();
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::ZeroGoodsAdjustmentUnsupported)
    );
}

#[test]
fn source_and_selection_identities_are_valid_and_unique() {
    let original = source(vec![line(1, "1", "10")], "10");
    for field in 0..7 {
        let mut s = original.clone();
        match field {
            0 => s.source.document_id = Uuid::nil(),
            1 => s.source.completed_revision = 0,
            2 => s.lines[0].line_id = Uuid::nil(),
            3 => s.lines[0].item_id = Uuid::nil(),
            4 => s.lines[0].seq = 0,
            5 => s.lines.clear(),
            6 => s.source.completed_revision = -1,
            _ => unreachable!(),
        }
        assert!(matches!(
            return_line_bases(&s),
            Err(ReturnError::InvalidIdentity(_)) | Err(ReturnError::InvalidSource { .. })
        ));
    }
    let mut selected = selection(&original, 0, "1");
    selected.selection_id = Uuid::nil();
    assert_eq!(
        value_return(&original, &[], &[selected]),
        Err(ReturnError::InvalidIdentity("selection_id"))
    );
    let mut s = source(vec![line(1, "1", "10"), line(2, "1", "10")], "20");
    s.lines[1].line_id = s.lines[0].line_id;
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::DuplicateSourceLine(s.lines[0].line_id))
    );
    s.lines[1].line_id = Uuid::new_v4();
    s.lines[1].seq = 1;
    assert_eq!(
        return_line_bases(&s),
        Err(ReturnError::DuplicateSourceSequence(1))
    );
}

#[test]
fn decimal_and_source_reconciliation_errors_are_rejected() {
    let original = source(vec![line(1, "1", "10")], "10");
    for invalid in [
        "",
        " ",
        "NaN",
        "Infinity",
        "1e0",
        "1_0",
        "1,0",
        "₹1",
        "1..0",
        ".",
        "+",
        "--1",
        "１２",
        "1 0",
        "0",
        "-1",
        "0.00000000000000000000000000001",
        "79228162514264337593543950336",
    ] {
        assert!(matches!(
            value_return(&original, &[], &[selection(&original, 0, invalid)]),
            Err(ReturnError::InvalidDecimal { .. })
        ));
    }
    assert_eq!(
        value_return(&original, &[], &[]),
        Err(ReturnError::EmptySelection)
    );
    for field in 0..6 {
        let mut s = original.clone();
        match field {
            0 => s.payable = "11".into(),
            1 => {
                s.payable = "10.001".into();
                s.precision_adjustment = "0.001".into();
            }
            2 => s.bill_discount = "11".into(),
            3 => s.source.kind = BillKind::Purchase,
            4 => s.lines[0].amounts = purchase("1", "10", "0", "0", "0").amounts,
            5 => {
                s.source.kind = BillKind::Purchase;
                s.lines[0].amounts = purchase("1", "7", "1", "1", "1").amounts;
            }
            _ => unreachable!(),
        }
        assert!(matches!(
            return_line_bases(&s),
            Err(ReturnError::InvalidSource { .. })
        ));
    }
}

#[test]
fn negative_purchase_components_are_never_inferred_or_accepted() {
    for index in 0..4 {
        let mut a = ["1", "0", "0", "0"];
        a[index] = "-1";
        let mut s = source(vec![purchase("1", a[0], a[1], a[2], a[3])], "1");
        s.source.kind = BillKind::Purchase;
        assert!(matches!(
            return_line_bases(&s),
            Err(ReturnError::InvalidDecimal { .. })
        ));
    }
}

#[test]
fn unrepresentable_component_boundary_is_rejected_not_double_rounded() {
    let s = source(vec![line(1, "1", "0.01")], "0.01");
    assert_eq!(
        value_return(
            &s,
            &[],
            &[selection(&s, 0, "0.4999999999999999999999999999")]
        ),
        Err(ReturnError::ArithmeticOverflow)
    );
}

#[test]
fn individually_safe_quantizations_cannot_cross_an_aggregate_money_midpoint() {
    let s = source(vec![line(1, "1", "0.01"), line(2, "1", "0.01")], "0.02");
    let quantity = "0.2499999999999999999999999999";
    // Each exact component is below .0025. Finite snapshots can both be .0025,
    // but their true sum remains below .005 and must never refund .01.
    for index in 0..2 {
        let single = value_return(&s, &[], &[selection(&s, index, quantity)]).unwrap();
        assert_amounts(&single.totals, "0.0025", "0", "-0.0025", "0");
    }
    assert_eq!(
        value_return(
            &s,
            &[],
            &[selection(&s, 0, quantity), selection(&s, 1, quantity)]
        ),
        Err(ReturnError::ArithmeticOverflow)
    );
}

#[test]
fn component_uncertainty_is_rederived_from_serialized_issuance_history() {
    let s = source(vec![line(1, "1", "0.01")], "0.01");
    let quantity = "0.2499999999999999999999999999";
    let first = value_return(&s, &[], &[selection(&s, 0, quantity)]).unwrap();
    let saved = serde_json::to_string(&issued(first)).unwrap();
    let history = vec![serde_json::from_str::<PriorReturn>(&saved).unwrap()];
    assert_eq!(
        value_return(&s, &history, &[selection(&s, 0, quantity)]),
        Err(ReturnError::ArithmeticOverflow)
    );
    // Only the final return is allowed to use the original exact budget instead
    // of establishing a fresh rounded proportional monetary boundary.
    let last = value_return(
        &s,
        &history,
        &[selection(&s, 0, "0.7500000000000000000000000001")],
    )
    .unwrap();
    assert_amounts(&last.state_after[0].amounts, "0.01", "0", "0", "0.01");
}

#[test]
fn reversal_keeps_both_original_and_inverse_quantization_bounds() {
    let s = source(vec![line(1, "1", "0.01")], "0.01");
    let first = value_return(
        &s,
        &[],
        &[selection(&s, 0, "0.2499999999999999999999999999")],
    )
    .unwrap();
    let id = Uuid::new_v4();
    let mut history = vec![PriorReturn::Issued {
        return_id: id,
        valuation: Box::new(first),
    }];
    let second = value_return(&s, &history, &[selection(&s, 0, "0.125")]).unwrap();
    history.push(issued(second));
    history.push(PriorReturn::Reversed {
        reversal_id: Uuid::new_v4(),
        return_id: id,
    });
    // The finite effective sum is .005 - 2e-28. A lost inverse bound of 1e-28
    // would falsely claim that money rounding was established. The deliberately
    // conservative bounds of both original and inverse cover the midpoint.
    assert_eq!(
        value_return(
            &s,
            &history,
            &[selection(&s, 0, "0.37499999999999999999999998")]
        ),
        Err(ReturnError::ArithmeticOverflow)
    );
    let final_part = value_return(&s, &history, &[selection(&s, 0, "0.875")]).unwrap();
    assert_amounts(&final_part.state_after[0].amounts, "0.01", "0", "0", "0.01");
}

#[test]
fn purchase_component_errors_are_bounded_together_not_tax_by_tax() {
    let mut s = source(vec![purchase("1", "0.01", "0.01", "0.01", "0")], "0.03");
    s.source.kind = BillKind::Purchase;
    assert_eq!(
        value_return(
            &s,
            &[],
            &[selection(&s, 0, "0.1666666666666666666666666666")]
        ),
        Err(ReturnError::ArithmeticOverflow)
    );
}

#[test]
fn coarse_component_scale_cannot_discard_monetary_fractions() {
    let amount = "40000000000000000000000000000";
    let s = source(vec![line(1, "3", amount)], amount);
    assert_eq!(
        value_return(&s, &[], &[selection(&s, 0, "1")]),
        Err(ReturnError::ArithmeticOverflow)
    );
    let exact = value_return(&s, &[], &[selection(&s, 0, "1.5")]).unwrap();
    assert_eq!(exact.totals.value, "20000000000000000000000000000");
}

#[test]
fn bill_discount_quantization_and_its_final_residual_both_retain_bounds() {
    let amount = "30000000000000000000000000000";
    let mut s = source(
        vec![line(1, "1", amount), line(2, "1", amount)],
        "59999999999999999999999999999",
    );
    s.bill_discount = "1".into();
    let bases = return_line_bases(&s).unwrap();
    assert_eq!(bases[0].amounts.bill_discount, "1");
    assert_eq!(bases[1].amounts.bill_discount, "0");
    for index in 0..2 {
        assert_eq!(
            value_return(&s, &[], &[selection(&s, index, "1")]),
            Err(ReturnError::ArithmeticOverflow)
        );
    }
    let full = value_return(&s, &[], &[selection(&s, 0, "1"), selection(&s, 1, "1")]).unwrap();
    assert_eq!(full.totals.value, s.payable);
}

#[test]
fn arithmetic_limits_never_lose_source_value_or_tiny_quantity() {
    let max = "79228162514264337593543950335";
    let s = source(vec![line(1, "1", max)], max);
    assert_eq!(
        value_return(&s, &[], &[selection(&s, 0, "1")])
            .unwrap()
            .totals
            .value,
        max
    );
    let s = source(vec![line(1, "1", max), line(2, "1", "1")], max);
    assert_eq!(return_line_bases(&s), Err(ReturnError::ArithmeticOverflow));
    let s = source(vec![line(1, "10000000000000000000000000000", "1")], "1");
    assert_eq!(
        value_return(
            &s,
            &[],
            &[
                selection(&s, 0, "1"),
                selection(&s, 0, "0.0000000000000000000000000001")
            ]
        ),
        Err(ReturnError::ArithmeticOverflow)
    );
}

#[test]
fn canonical_serializable_output_does_not_rewrite_raw_input() {
    let mut s = source(vec![line(1, " +2.000 ", "012.3400")], " +12.3400 ");
    s.bill_discount = "-0.000".into();
    let before = s.clone();
    let result = value_return(&s, &[], &[selection(&s, 0, " +0.5000 ")]).unwrap();
    assert_eq!(s, before);
    assert_eq!(result.lines[0].quantity, "0.5");
    assert_amounts(&result.totals, "3.085", "0", "0.005", "3.09");
    let json = serde_json::to_string(&result).unwrap();
    assert_eq!(
        serde_json::from_str::<ReturnValuationSnapshot>(&json).unwrap(),
        result
    );
}
