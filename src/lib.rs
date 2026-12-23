//! Ratib (راتب): UAE payroll. The calculation itself is the `ratib-engine` crate (pure, no I/O); this crate is the
//! HTTP API around it: PostgreSQL, the run steps with maker-checker, WPS files, PDFs, the job queue, the audit log.

pub mod app;
pub mod audit;
pub mod auth;
pub mod clock;
pub mod company;
pub mod config;
pub mod db;
pub mod demo;
pub mod documents;
pub mod error;
pub mod http;
pub mod imports;
pub mod jobs;
pub mod leave;
pub mod payroll;
pub mod pdf;
pub mod reports;
pub mod runs;
pub mod users;
pub mod wps;

/// Logs to stderr: readable lines, or JSON lines with `LOG_FORMAT=json`. `RUST_LOG` chooses what is logged. A value
/// that cannot be read stops the start, like every other setting: logs that are missing are missed too late.
pub fn init_tracing() -> anyhow::Result<()> {
    use anyhow::{Context, bail};
    use tracing_subscriber::{EnvFilter, fmt};
    let set = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let filter = set("RUST_LOG").unwrap_or_else(|| "info,sqlx=warn,tower_http=info".into());
    let filter = EnvFilter::try_new(&filter).with_context(|| format!("RUST_LOG={filter} cannot be read"))?;
    let builder = fmt().with_env_filter(filter).with_writer(std::io::stderr);
    let _ = match set("LOG_FORMAT").as_deref() {
        None | Some("text") => builder.compact().try_init(),
        Some("json") => builder.json().try_init(),
        Some(other) => bail!("LOG_FORMAT={other} is neither text nor json"),
    };
    Ok(())
}
