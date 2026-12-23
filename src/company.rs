//! The company of a server without the demo: its name, its branches (each an establishment with its MOHRE number and
//! the account that pays the salaries) and its departments. There is no page for it, because it is done once: a JSON
//! file and `ratib-api company <file.json>`. Everything else is entered in the web app.

use anyhow::{Context, bail, ensure};
use ratib_engine::ids;
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub name: String,
    pub name_ar: String,
    pub trade_licence: String,
    pub address: String,
    pub address_ar: String,
    pub branches: Vec<Branch>,
    pub departments: Vec<Department>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    /// "DXB": the branch is found again by it when the file is read a second time.
    pub code: String,
    pub name: String,
    pub name_ar: String,
    pub emirate: String,
    /// The number of the establishment at MOHRE, 13 digits.
    pub establishment_id: String,
    pub bank_name: String,
    /// The routing code of the bank, 9 digits.
    pub bank_routing_code: String,
    /// The account that the salaries are paid from.
    pub bank_iban: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Department {
    pub code: String,
    pub name: String,
    pub name_ar: String,
    pub cost_centre: String,
}

fn text(what: &str, value: &str) -> anyhow::Result<()> {
    let n = value.trim().chars().count();
    ensure!((1..=200).contains(&n) && !value.chars().any(char::is_control), "{what}: 1 to 200 characters on one line");
    Ok(())
}

impl Setup {
    /// Reads the file and checks every value: a wrong establishment number or account would only show when the first
    /// salary file is refused.
    pub fn read(json: &str) -> anyhow::Result<Self> {
        let s: Self = serde_json::from_str(json.trim_start_matches('\u{feff}')).context("the file cannot be read")?;
        for (what, value) in [
            ("name", &s.name),
            ("name_ar", &s.name_ar),
            ("trade_licence", &s.trade_licence),
            ("address", &s.address),
            ("address_ar", &s.address_ar),
        ] {
            text(what, value)?;
        }
        ensure!(!s.branches.is_empty() && !s.departments.is_empty(), "at least one branch and one department");
        let mut codes = HashSet::new();
        for b in &s.branches {
            for (what, value) in
                [("code", &b.code), ("name", &b.name), ("name_ar", &b.name_ar), ("emirate", &b.emirate), ("bank_name", &b.bank_name)]
            {
                text(&format!("branch {}: {what}", b.code), value)?;
            }
            ensure!(codes.insert(&b.code), "branch {} is in the file twice", b.code);
            ensure!(ids::establishment_id_valid(&b.establishment_id), "branch {}: establishment_id has 13 digits", b.code);
            ensure!(ids::routing_code_valid(&b.bank_routing_code), "branch {}: bank_routing_code has 9 digits", b.code);
            ensure!(ids::iban_valid(&b.bank_iban), "branch {}: the check digits of bank_iban do not match", b.code);
        }
        let mut codes = HashSet::new();
        for d in &s.departments {
            for (what, value) in [("code", &d.code), ("name", &d.name), ("name_ar", &d.name_ar), ("cost_centre", &d.cost_centre)] {
                text(&format!("department {}: {what}", d.code), value)?;
            }
            ensure!(codes.insert(&d.code), "department {} is in the file twice", d.code);
        }
        Ok(s)
    }
}

/// Writes the company, all or nothing. A second time it changes what is there; a branch or department that is no
/// longer in the file stays, because people and paid runs may belong to it.
pub async fn save(db: &PgPool, s: &Setup) -> anyhow::Result<()> {
    let demo = sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM demo_state) AS "e!""#).fetch_one(db).await?;
    if demo {
        bail!("this database holds the demo, which would write over the company: use another database and DEMO=false");
    }
    let mut tx = db.begin().await?;
    sqlx::query!(
        "INSERT INTO company (name, name_ar, trade_licence, address, address_ar) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name, name_ar = EXCLUDED.name_ar, trade_licence = EXCLUDED.trade_licence,
                                        address = EXCLUDED.address, address_ar = EXCLUDED.address_ar",
        s.name,
        s.name_ar,
        s.trade_licence,
        s.address,
        s.address_ar
    )
    .execute(&mut *tx)
    .await?;
    for b in &s.branches {
        sqlx::query!(
            "INSERT INTO branches (id, code, name, name_ar, emirate, establishment_id, bank_name, bank_routing_code, bank_iban)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (code) DO UPDATE SET name = EXCLUDED.name, name_ar = EXCLUDED.name_ar, emirate = EXCLUDED.emirate,
                 establishment_id = EXCLUDED.establishment_id, bank_name = EXCLUDED.bank_name,
                 bank_routing_code = EXCLUDED.bank_routing_code, bank_iban = EXCLUDED.bank_iban",
            Uuid::now_v7(),
            b.code,
            b.name,
            b.name_ar,
            b.emirate,
            b.establishment_id,
            b.bank_name,
            b.bank_routing_code,
            b.bank_iban
        )
        .execute(&mut *tx)
        .await
        .with_context(|| format!("branch {}", b.code))?;
    }
    for d in &s.departments {
        sqlx::query!(
            "INSERT INTO departments (id, code, name, name_ar, cost_centre) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (code) DO UPDATE SET name = EXCLUDED.name, name_ar = EXCLUDED.name_ar, cost_centre = EXCLUDED.cost_centre",
            Uuid::now_v7(),
            d.code,
            d.name,
            d.name_ar,
            d.cost_centre
        )
        .execute(&mut *tx)
        .await
        .with_context(|| format!("department {}", d.code))?;
    }
    let details = json!({ "branches": s.branches.len(), "departments": s.departments.len() });
    crate::audit::system(&mut *tx, "company.set", "company", "1", None, details).await?;
    tx.commit().await?;
    Ok(())
}
