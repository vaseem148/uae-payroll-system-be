//! A final settlement is the last month's payslip: the salary up to the last day, the gratuity, unused leave, less
//! what is still owed. "What if I leave on X" is the same calculation with X as the last day.

use crate::payslip::{Payslip, Section, is_settlement};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Settlement {
    /// Salary and other pay of the last month, up to the last day.
    pub pending_salary: Decimal,
    pub gratuity: Decimal,
    pub leave_encashment: Decimal,
    pub deductions: Decimal,
    pub total: Decimal,
}

impl Settlement {
    pub fn of(payslip: &Payslip) -> Self {
        let sum = |f: &dyn Fn(&str) -> bool| -> Decimal {
            payslip.lines.iter().filter(|l| l.section == Section::Earning && f(&l.code)).map(|l| l.amount).sum()
        };
        // A settlement that comes late is paid as a correction, whose lines have the same codes after "retro_".
        let part = |code: &str| sum(&|c| c.strip_prefix("retro_").unwrap_or(c) == code);
        let gratuity = part("gratuity");
        let leave_encashment = part("leave_encashment");
        let pending_salary = sum(&|c| !is_settlement(c));
        Self { pending_salary, gratuity, leave_encashment, deductions: payslip.deductions, total: payslip.net }
    }
}
