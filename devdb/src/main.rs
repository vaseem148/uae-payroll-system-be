//! Keeps the local PostgreSQL running on port 55016, for the tests and for compiling the checked queries.

use ratib_devdb::{DATABASE, Local, url};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    match Local::start().await? {
        None => println!("PostgreSQL already runs: {}", url(DATABASE)),
        Some(server) => {
            println!("PostgreSQL runs: {}\nCtrl+C stops it.", url(DATABASE));
            tokio::signal::ctrl_c().await?;
            server.stop().await;
        }
    }
    Ok(())
}
