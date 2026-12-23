//! "How was this worked out?" Every number on a payslip is the root of a small tree: what it is, the formula,
//! the numbers that went in (each of them a tree again), and the rule with its source.

use crate::{
    money,
    rules::{RuleRef, RuleSet},
    text::Text,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Aed,
    Days,
    Hours,
    /// A share: 0.25 is shown as 25%.
    Rate,
    Years,
    Count,
    Date,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(no_recursion))]
pub struct Explain {
    pub label: Text,
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = "decimal"))]
    pub value: Decimal,
    pub unit: Unit,
    /// For `Unit::Date`: the day, as YYYY-MM-DD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<chrono::NaiveDate>,
    /// The calculation with the numbers filled in: "10,000.00 × 17 ÷ 31".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<RuleRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Text>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Explain>,
}

impl Explain {
    pub fn new(label: Text, value: Decimal, unit: Unit) -> Self {
        Self { label, value, unit, date: None, formula: None, rule: None, note: None, inputs: Vec::new() }
    }

    pub fn aed(label: Text, value: Decimal) -> Self {
        Self::new(label, value, Unit::Aed)
    }

    pub fn days(label: Text, value: impl Into<Decimal>) -> Self {
        Self::new(label, value.into(), Unit::Days)
    }

    pub fn hours(label: Text, value: Decimal) -> Self {
        Self::new(label, value, Unit::Hours)
    }

    pub fn rate(label: Text, value: Decimal) -> Self {
        Self::new(label, value, Unit::Rate)
    }

    pub fn count(label: Text, value: impl Into<Decimal>) -> Self {
        Self::new(label, value.into(), Unit::Count)
    }

    pub fn on(label: Text, date: chrono::NaiveDate) -> Self {
        Self { date: Some(date), ..Self::new(label, Decimal::ZERO, Unit::Date) }
    }

    pub fn formula(mut self, formula: Text) -> Self {
        self.formula = Some(formula);
        self
    }

    pub fn note(mut self, note: Text) -> Self {
        self.note = Some(note);
        self
    }

    pub fn input(mut self, input: Explain) -> Self {
        self.inputs.push(input);
        self
    }

    pub fn inputs(mut self, inputs: impl IntoIterator<Item = Explain>) -> Self {
        self.inputs.extend(inputs);
        self
    }

    /// Ties this number to a rule of the rule set, with its source.
    pub fn rule(mut self, rules: &RuleSet, path: &str) -> Self {
        self.rule = rules.cite(path);
        self
    }

    /// How the value is written on screen and in the PDF.
    pub fn shown(&self) -> String {
        match self.unit {
            Unit::Aed => money::aed(self.value),
            Unit::Rate => money::pct(self.value),
            Unit::Date => self.date.map(|d| d.to_string()).unwrap_or_default(),
            _ => money::num(self.value),
        }
    }

    /// Every node of the tree, depth first. For tests and the PDF.
    pub fn walk(&self) -> Vec<&Explain> {
        let mut all = vec![self];
        for input in &self.inputs {
            all.extend(input.walk());
        }
        all
    }
}
