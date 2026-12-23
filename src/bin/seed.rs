//! Empties the database and writes the demo's story for today again: `cargo run --bin seed -- --yes`. Stop the API
//! first: the schema is made anew.
//!
//! Uses DATABASE_URL, or the local development PostgreSQL when it is not set. Refuses to run when DEMO is off, and on a
//! database that holds a company which the demo did not write.

use ratib_api::{config::Config, db, demo};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    ratib_api::init_tracing()?;
    if !std::env::args().any(|a| a == "--yes") {
        eprintln!("This deletes everything in the database and loads the demo data again. Run it with --yes.");
        std::process::exit(2);
    }
    let config = Config::from_env()?;
    anyhow::ensure!(config.demo, "DEMO is off: this database is not a demo, so the seed will not touch it");
    let (pool, local) = db::open(&config).await?;
    let found = demo::fresh::read(&pool, config.today()).await?;
    anyhow::ensure!(found != demo::fresh::Verdict::NotDemo, "this database holds data that the demo did not write: it is left as it is");
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public;").execute(&pool).await?;
    db::MIGRATOR.run(&pool).await?;
    demo::fresh::write(&pool, config.today()).await?;
    let (people, runs) = sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT count(*) FROM employees), (SELECT count(*) FROM payroll_runs)")
        .fetch_one(&pool)
        .await?;
    println!("Demo loaded: {people} people, {runs} payroll runs.");
    pool.close().await;
    if let Some(local) = local {
        local.stop().await;
    }
    Ok(())
}
