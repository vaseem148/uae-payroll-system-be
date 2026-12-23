//! The engine against a second calculator that was written from the text of the law (`by_hand/calculator.py`): every
//! line and the net pay of 18 payslips and 7 final settlements have to agree to the fils.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ratib_engine::{
    payslip::{PayInput, Section, calculate},
    rules::defaults,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Case {
    name: String,
    input: PayInput,
    /// Amounts by line code, and "net".
    expected: BTreeMap<String, Decimal>,
}

#[test]
fn the_engine_agrees_with_a_calculator_written_from_the_law() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("by_hand/cases.json")).unwrap();
    assert!(cases.len() >= 25);
    let mut wrong = Vec::new();
    for case in cases {
        let slip = calculate(&defaults::uae_2026(), &case.input);
        let mut got: BTreeMap<String, Decimal> = BTreeMap::from([("net".to_owned(), slip.net)]);
        // The share of the government is not paid by the company; what stays 0 is left out on both sides.
        for l in slip.lines.iter().filter(|l| !l.amount.is_zero() && l.code != "pension_government") {
            assert!(l.section != Section::Deduction || l.amount > Decimal::ZERO);
            *got.entry(l.code.clone()).or_default() += l.amount;
        }
        if got != case.expected {
            wrong.push(format!("{}\n  engine {got:?}\n  by hand {:?}", case.name, case.expected));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
