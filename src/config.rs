use crate::clock;
use anyhow::{Context, bail};
use chrono::{NaiveDate, NaiveDateTime, Utc};
use rand::RngExt;
use std::time::Duration;

/// The first sign-in of a server that runs without the demo: read from the environment while there is no user yet.
#[derive(Clone)]
pub struct FirstUser {
    pub email: String,
    pub name: String,
    pub password: String,
    pub roles: Vec<String>,
}

/// Everything that can be set from outside. `.env.example` explains each line. A value that cannot be read stops the
/// start with a message: a typo in `PRODUCTION` must never quietly start the open development mode.
#[derive(Clone)]
pub struct Config {
    /// 127.0.0.1 unless PRODUCTION is set or HOST says otherwise.
    pub host: String,
    pub port: u16,
    /// None: the binary starts its own PostgreSQL (only when built with the `tools` feature).
    pub database_url: Option<String>,
    pub db_connections: u32,
    pub jwt_secret: Vec<u8>,
    /// Origins of the web app, for CORS. The web app normally calls through its own `/api` proxy.
    pub web_origins: Vec<String>,
    /// Number of proxies in front of the server that append to X-Forwarded-For.
    pub proxy_hops: usize,
    /// Demo data and the one-click demo sign-in.
    pub demo: bool,
    pub access_ttl: Duration,
    pub refresh_ttl: Duration,
    /// How long a used refresh token still works: two tabs reloading at once both send the same one.
    pub refresh_grace: Duration,
    /// Workers that take jobs (PDFs, imports) from the queue in this process.
    pub workers: usize,
    /// A fixed "today" for the tests. Never set from the environment.
    pub fixed_today: Option<NaiveDate>,
    pub first_user: Option<FirstUser>,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let production = flag("PRODUCTION", false)?;
        let jwt_secret = match var("JWT_SECRET") {
            Some(s) if s.len() >= 32 => s.into_bytes(),
            Some(_) => bail!("JWT_SECRET must have at least 32 characters"),
            None if production => bail!("JWT_SECRET is not set"),
            None => {
                let mut secret = vec![0u8; 32];
                rand::rng().fill(&mut secret[..]);
                secret
            }
        };
        let web_origins = parse_origins(var("WEB_ORIGINS").as_deref(), production)?;
        let database_url = var("DATABASE_URL");
        if let Some(url) = &database_url {
            direct_address(url)?;
        } else if production {
            bail!("DATABASE_URL is not set");
        }
        let db_connections = number("DB_CONNECTIONS", 10, 2, 100)?;
        let workers = number("WORKERS", 2, 0, 16)?;
        enough_connections(db_connections, workers)?;
        Ok(Self {
            host: var("HOST").unwrap_or_else(|| if production { "0.0.0.0".into() } else { "127.0.0.1".into() }),
            port: number("PORT", 4016, 1, 65_535)?,
            database_url,
            db_connections,
            jwt_secret,
            web_origins,
            proxy_hops: number("PROXY_HOPS", 0, 0, 5)?,
            demo: flag("DEMO", !production)?,
            access_ttl: Duration::from_secs(number("ACCESS_TTL_SECONDS", 900, 60, 3_600)?),
            refresh_ttl: Duration::from_secs(number("REFRESH_TTL_DAYS", 14u64, 1, 90)? * 86_400),
            refresh_grace: Duration::from_secs(30),
            workers,
            fixed_today: None,
            first_user: first_user()?,
        })
    }

    /// Fixed values, independent of the environment, on the day the demo story was written for.
    pub fn for_tests() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 0,
            database_url: None,
            db_connections: 10,
            jwt_secret: b"only-for-tests-only-for-tests-only".to_vec(),
            web_origins: vec!["http://localhost:3016".into()],
            proxy_hops: 0,
            demo: true,
            access_ttl: Duration::from_secs(900),
            refresh_ttl: Duration::from_secs(86_400),
            refresh_grace: Duration::from_secs(30),
            workers: 1,
            fixed_today: NaiveDate::from_ymd_opt(2026, 12, 22),
            first_user: None,
        }
    }

    /// Today in the UAE (or the fixed day of the tests).
    pub fn today(&self) -> NaiveDate {
        self.fixed_today.unwrap_or_else(clock::uae_today)
    }

    /// UAE wall-clock time now, on [`Config::today`].
    pub fn now_uae(&self) -> NaiveDateTime {
        let now = clock::uae(Utc::now());
        self.fixed_today.map_or(now, |day| day.and_time(now.time()))
    }
}

/// Origins as a browser sends them: scheme, host and maybe a port, without a path. In production they have to be named,
/// and only this computer may be reached without TLS: the refresh cookie is `Secure` because an origin is https.
fn parse_origins(value: Option<&str>, production: bool) -> anyhow::Result<Vec<String>> {
    let value = match value {
        Some(v) => v,
        None if production => bail!("WEB_ORIGINS is not set: the address of the web app, like https://ratib.example"),
        None => "http://localhost:3016,http://127.0.0.1:3016",
    };
    let origins: Vec<String> =
        value.split(',').map(|o| o.trim().trim_end_matches('/').to_ascii_lowercase()).filter(|o| !o.is_empty()).collect();
    if origins.is_empty() {
        bail!("WEB_ORIGINS holds no origin");
    }
    for o in &origins {
        let (scheme, host) = o.split_once("://").unwrap_or_default();
        let known = matches!(scheme, "http" | "https");
        let plain = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
        if !known || !plain {
            bail!("WEB_ORIGINS: {o} is not an origin like https://ratib.example (no path, no *)");
        }
        let here = ["localhost", "127.0.0.1", "[::1]"].iter().any(|h| host == *h || host.starts_with(&format!("{h}:")));
        if production && scheme == "http" && !here {
            bail!("WEB_ORIGINS: {o} has to be https in production");
        }
    }
    Ok(origins)
}

/// Every worker keeps one connection to be told of new jobs, and takes a second one while it works. With fewer
/// connections than that, all of them could be waiting for each other and no request would be answered.
fn enough_connections(connections: u32, workers: usize) -> anyhow::Result<()> {
    let needed = 2 * workers as u32 + 2;
    if connections < needed {
        bail!("DB_CONNECTIONS={connections} is too few for WORKERS={workers}: at least {needed}");
    }
    Ok(())
}

/// A pooled address (Neon writes `-pooler` into the host) gives a connection for one transaction only. LISTEN and the
/// locks of the migrations and of the demo belong to a session: they would be lost, or stay behind for ever.
fn direct_address(url: &str) -> anyhow::Result<()> {
    let host = url.split_once('@').map_or(url, |(_, rest)| rest).split(['/', '?']).next().unwrap_or_default();
    if host.contains("-pooler.") {
        bail!("DATABASE_URL is a pooled address: take the direct one (at Neon, the host without `-pooler`)");
    }
    Ok(())
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// true/false, 1/0, yes/no, on/off. Anything else is refused.
fn flag(name: &str, default: bool) -> anyhow::Result<bool> {
    parse_flag(name, var(name).as_deref(), default)
}

fn parse_flag(name: &str, value: Option<&str>, default: bool) -> anyhow::Result<bool> {
    match value.map(str::to_ascii_lowercase) {
        None => Ok(default),
        Some(v) => match v.as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => bail!("{name}={v} is not a yes or a no: write true or false"),
        },
    }
}

fn number<T>(name: &str, default: T, min: T, max: T) -> anyhow::Result<T>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display + Copy,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    parse_number(name, var(name).as_deref(), default, min, max)
}

fn parse_number<T>(name: &str, value: Option<&str>, default: T, min: T, max: T) -> anyhow::Result<T>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display + Copy,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let value = match value {
        Some(v) => v.parse().with_context(|| format!("{name} is not a valid number"))?,
        None => default,
    };
    if value < min || value > max {
        bail!("{name} must be between {min} and {max}");
    }
    Ok(value)
}

fn first_user() -> anyhow::Result<Option<FirstUser>> {
    let Some(email) = var("FIRST_USER_EMAIL") else { return Ok(None) };
    let email = email.to_lowercase();
    if !crate::users::email_ok(&email) {
        bail!("FIRST_USER_EMAIL is not an email address");
    }
    let password = var("FIRST_USER_PASSWORD").context("FIRST_USER_PASSWORD is needed with FIRST_USER_EMAIL")?;
    if password.chars().count() < 12 {
        bail!("FIRST_USER_PASSWORD needs at least 12 characters");
    }
    let roles: Vec<String> =
        var("FIRST_USER_ROLES").unwrap_or_else(|| "hr".into()).split(',').map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect();
    if roles.is_empty() || roles.iter().any(|r| !matches!(r.as_str(), "hr" | "finance" | "auditor")) {
        bail!("FIRST_USER_ROLES is a list of hr, finance and auditor");
    }
    Ok(Some(FirstUser { name: var("FIRST_USER_NAME").unwrap_or_else(|| email.clone()), email, password, roles }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_that_cannot_be_read_stops_the_start() {
        assert!(parse_flag("PRODUCTION", Some("yes please"), false).is_err());
        assert!(parse_flag("PRODUCTION", Some("TRUE"), false).is_ok_and(|v| v));
        assert!(parse_flag("DEMO", Some("off"), true).is_ok_and(|v| !v));
        assert!(parse_flag("DEMO", None, true).is_ok_and(|v| v));
    }

    #[test]
    fn production_needs_its_web_address_over_https() {
        assert_eq!(parse_origins(None, false).unwrap().len(), 2);
        assert!(parse_origins(None, true).is_err(), "the cookie would not be Secure");
        assert!(parse_origins(Some("http://ratib.example"), true).is_err());
        assert!(parse_origins(Some("http://localhost.evil.example"), true).is_err());
        assert_eq!(parse_origins(Some("http://localhost:3016"), true).unwrap(), ["http://localhost:3016"], "a try-out of the image");
        assert_eq!(
            parse_origins(Some(" https://Ratib.example/ , https://b.example"), true).unwrap(),
            ["https://ratib.example", "https://b.example"]
        );
        for bad in
            ["https://ratib.example/app", "*", "https://*.example", "ratib.example", "https://", ",", "https://a.example https://b.example"]
        {
            assert!(parse_origins(Some(bad), false).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_pooled_or_too_small_database_stops_the_start() {
        assert!(direct_address("postgresql://u:p-pooler.x@ep-one.eu.aws.neon.tech/ratib?sslmode=require").is_ok());
        assert!(direct_address("postgresql://u:p@ep-one-pooler.eu.aws.neon.tech/ratib?sslmode=require").is_err());
        assert!(enough_connections(2, 2).is_err(), "both taken by the listeners of the workers");
        assert!(enough_connections(5, 1).is_ok(), "render.yaml");
        assert!(enough_connections(10, 2).is_ok(), "the defaults");
        assert!(enough_connections(2, 0).is_ok());
    }

    #[test]
    fn numbers_have_limits() {
        assert!(parse_number("WORKERS", Some("100000"), 2usize, 0, 16).is_err());
        assert!(parse_number("WORKERS", Some("-1"), 2i64, 0, 16).is_err());
        assert!(parse_number("WORKERS", Some("four"), 2usize, 0, 16).is_err());
        assert!(parse_number("WORKERS", Some("4"), 2usize, 0, 16).is_ok_and(|v| v == 4));
        assert!(parse_number("WORKERS", None, 2usize, 0, 16).is_ok_and(|v| v == 2));
    }
}
