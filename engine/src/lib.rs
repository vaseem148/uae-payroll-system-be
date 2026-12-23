//! Ratib's payroll engine: pure functions, no database, no clock, no network.
//!
//! `payslip::calculate` turns (contract versions, attendance, leave, one-off items, rule set) into payslip lines.
//! Every line carries an [`explain::Explain`] tree: the formula, the inputs, the rule and where the rule comes from.
//! The same inputs always give the same payslip, to the fils.
//!
//! - [`rules`]: statutory values as versioned data with their sources, never constants in the calculation.
//! - [`leave`]: annual leave accrual, sick and maternity pay bands.
//! - [`gratuity`]: end-of-service gratuity; [`settlement`] puts a final settlement together.
//! - [`sif`]: the Wage Protection System salary file, built and validated field by field.
//! - [`ids`]: IBAN, Emirates ID and other identifier formats.

pub mod explain;
pub mod gratuity;
pub mod ids;
pub mod leave;
pub mod money;
pub mod payslip;
pub mod period;
pub mod rules;
pub mod settlement;
pub mod sif;
pub mod text;

pub use explain::{Explain, Unit};
pub use money::{fils, rate};
pub use period::Period;
pub use rules::RuleSet;
pub use text::Text;
