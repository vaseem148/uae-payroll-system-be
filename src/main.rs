//! The Ratib API server.
//!
//! - `ratib-api`: serves on PORT (4016). Without DATABASE_URL it starts its own PostgreSQL on port 55016 (development
//!   builds only) and migrates. With DEMO on it writes the demo's story for today when the database has none, or one
//!   that no longer reaches yesterday (see `demo::fresh`); with DEMO off it makes the first account from
//!   FIRST_USER_EMAIL while there is none.
//! - `ratib-api openapi`: prints the OpenAPI document, which the web app's typed client is generated from.
//! - `ratib-api company <file.json>`: sets up the company, its branches and departments of a server without the demo
//!   (`company.example.json` shows the file). Running it again with a changed file changes them.
//! - `ratib-api user add <email> <name> <roles>`: adds an account; the password is read from RATIB_PASSWORD.

use anyhow::Context;
use ratib_api::{app::Server, company, config::Config, db, users};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("openapi") {
        println!("{}", ratib_api::app::openapi().to_pretty_json()?);
        return Ok(());
    }
    ratib_api::init_tracing()?;
    let config = Config::from_env()?;
    match args.first().map(String::as_str) {
        None => {}
        Some("user") => return user_command(&config, &args[1..]).await,
        Some("company") => return company_command(&config, &args[1..]).await,
        // Not a quiet start of the server: a command with a typing mistake would look as if it had worked.
        Some(other) => anyhow::bail!("unknown command {other}: openapi, company, user, or nothing to serve"),
    }
    let (pool, local) = db::open(&config).await?;
    let listener = TcpListener::bind((config.host.as_str(), config.port)).await?;
    let server = Server::start(config, pool.clone(), listener).await?;
    tracing::info!(address = %server.address, "Ratib API ready");
    shutdown_signal().await;
    tracing::info!("stopping");
    server.stop().await;
    pool.close().await;
    if let Some(local) = local {
        local.stop().await;
    }
    Ok(())
}

/// `user add <email> <name> <roles>`, roles separated by commas. The password comes from RATIB_PASSWORD, so that it
/// stays out of the shell history.
async fn user_command(config: &Config, args: &[String]) -> anyhow::Result<()> {
    let [action, email, name, roles] = args else {
        anyhow::bail!("usage: ratib-api user add <email> <name> <hr,finance,employee,auditor>  (password in RATIB_PASSWORD)");
    };
    anyhow::ensure!(action == "add", "the only user command is `add`");
    let password = std::env::var("RATIB_PASSWORD").map_err(|_| anyhow::anyhow!("set RATIB_PASSWORD to the new account's password"))?;
    let roles: Vec<String> = roles.split(',').map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect();
    let (pool, local) = db::open(config).await?;
    let id = users::add(&pool, email, name, &password, &roles).await;
    pool.close().await;
    if let Some(local) = local {
        local.stop().await;
    }
    println!("account {} added", id?);
    Ok(())
}

/// `company <file.json>`: see `company::Setup`.
async fn company_command(config: &Config, args: &[String]) -> anyhow::Result<()> {
    let [file] = args else { anyhow::bail!("usage: ratib-api company <file.json>  (see company.example.json)") };
    let text = std::fs::read_to_string(file).with_context(|| format!("cannot read {file}"))?;
    let setup = company::Setup::read(&text)?;
    let (pool, local) = db::open(config).await?;
    let saved = company::save(&pool, &setup).await;
    pool.close().await;
    if let Some(local) = local {
        local.stop().await;
    }
    saved?;
    println!("{} is set up. Branches: {}, departments: {}", setup.name, setup.branches.len(), setup.departments.len());
    Ok(())
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}
