//! PostgreSQL for development and tests on port 55016: downloaded once, data in `.pgdata`, nothing installed.
//! The API starts it by itself when `DATABASE_URL` is not set; `cargo run -p ratib-devdb` keeps it running alone.

use anyhow::Context;
use postgresql_archive::{Version, configuration::theseus, matcher};
use postgresql_embedded::{PostgreSQL, Settings, VersionReq};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::{path::PathBuf, time::Duration};

pub const PORT: u16 = 55016;
const PASSWORD: &str = "local-only";
pub const DATABASE: &str = "ratib";

pub fn url(database: &str) -> String {
    format!("postgresql://postgres:{PASSWORD}@127.0.0.1:{PORT}/{database}")
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join(".pgdata")
}

/// Archives for Windows are built with MSVC only, and they run whatever compiled this program.
fn is_ours(_: &str, name: &str, version: &Version) -> postgresql_archive::Result<bool> {
    let target = if cfg!(windows) { "x86_64-pc-windows-msvc" } else { matcher::target() };
    Ok(name == format!("postgresql-{version}-{target}.tar.gz"))
}

pub struct Local(PostgreSQL);

impl Local {
    /// None when a server from another terminal already answers on the port.
    pub async fn start() -> anyhow::Result<Option<Self>> {
        let running = PgConnection::connect(&url("postgres")).await.is_ok();
        let server = if running {
            None
        } else {
            let root = root();
            matcher::registry::register(|url| Ok(url == theseus::URL), is_ours)?;
            let mut postgres = PostgreSQL::new(Settings {
                version: VersionReq::parse("=16.15.0").context("version")?,
                installation_dir: root.join("server"),
                data_dir: root.join("data"),
                password_file: root.join("password"),
                host: "127.0.0.1".into(),
                port: PORT,
                password: PASSWORD.into(),
                temporary: false,
                timeout: Some(Duration::from_secs(120)),
                configuration: [("max_connections", "200"), ("shared_buffers", "128MB")].map(|(k, v)| (k.into(), v.into())).into(),
                ..Settings::default()
            });
            postgres.setup().await.context("cannot install the local PostgreSQL")?;
            postgres.start().await.context("cannot start the local PostgreSQL")?;
            Some(Self(postgres))
        };
        create(DATABASE).await?;
        Ok(server)
    }

    pub async fn stop(self) {
        if let Err(e) = self.0.stop().await {
            tracing::warn!(error = %e, "the local PostgreSQL did not stop");
        }
    }
}

/// Creates a database if it is missing. ICU, because the locale of a Windows machine is no help with Arabic.
pub async fn create(name: &str) -> anyhow::Result<()> {
    let mut admin = PgConnection::connect(&url("postgres")).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)").bind(name).fetch_one(&mut admin).await?;
    if !exists {
        sqlx::query(AssertSqlSafe(format!(
            "CREATE DATABASE \"{name}\" TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER icu ICU_LOCALE 'und' LOCALE 'C'"
        )))
        .execute(&mut admin)
        .await?;
    }
    Ok(())
}

pub async fn drop(name: &str) -> anyhow::Result<()> {
    let mut admin = PgConnection::connect(&url("postgres")).await?;
    sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))).execute(&mut admin).await?;
    Ok(())
}
