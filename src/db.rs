use crate::config::Config;
use anyhow::Context;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::time::Duration;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub async fn connect(url: &str, connections: u32) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
        .connect(url)
        .await
        .context("cannot connect to PostgreSQL")
}

/// Connects to DATABASE_URL. Without one, a local PostgreSQL is started and has to be kept alive by
/// the caller until the end of the program.
pub async fn open(config: &Config) -> anyhow::Result<(PgPool, Option<Local>)> {
    let (url, local) = match &config.database_url {
        Some(url) => (url.clone(), None),
        None => start_local().await?,
    };
    let pool = connect(&url, config.db_connections).await?;
    MIGRATOR.run(&pool).await.context("cannot migrate the database")?;
    Ok((pool, local))
}

#[cfg(feature = "tools")]
pub use ratib_devdb::Local;

#[cfg(feature = "tools")]
async fn start_local() -> anyhow::Result<(String, Option<Local>)> {
    tracing::info!("DATABASE_URL is not set: starting the local PostgreSQL on port {} (downloaded once into .pgdata)", ratib_devdb::PORT);
    let local = Local::start().await?;
    Ok((ratib_devdb::url(ratib_devdb::DATABASE), local))
}

#[cfg(not(feature = "tools"))]
pub struct Local;

#[cfg(not(feature = "tools"))]
impl Local {
    pub async fn stop(self) {}
}

#[cfg(not(feature = "tools"))]
async fn start_local() -> anyhow::Result<(String, Option<Local>)> {
    anyhow::bail!("DATABASE_URL is not set")
}
