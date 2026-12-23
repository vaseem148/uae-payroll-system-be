//! A world for each test: its own database, cloned from a template that holds the whole demo (fourteen locked
//! months, December open), and its own servers on free ports. Needs TEST_DATABASE_URL, or the local PostgreSQL of
//! development (`cargo run -p ratib-devdb`).

#![allow(dead_code)]

use ratib_api::{app::Server, auth, config::Config, db, demo};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::{
    net::TcpListener,
    sync::{Mutex, OnceCell},
};
use uuid::Uuid;

static TEMPLATE: OnceCell<String> = OnceCell::const_new();
/// CREATE DATABASE … TEMPLATE needs the template to itself: one at a time.
static CLONING: Mutex<()> = Mutex::const_new(());

fn admin_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| ratib_devdb::url("postgres"))
}

fn with_database(url: &str, name: &str) -> String {
    let (server, _) = url.rsplit_once('/').expect("a url with a database");
    format!("{server}/{name}")
}

async fn admin() -> PgConnection {
    PgConnection::connect(&admin_url())
        .await
        .expect("no PostgreSQL for the tests: set TEST_DATABASE_URL or start the local one with `cargo run -p ratib-devdb`")
}

/// The template is named after what the demo is made of, so that a change to any of it makes a new one.
fn template_name() -> String {
    let mut h = Sha256::new();
    for migration in db::MIGRATOR.iter() {
        h.update(&migration.checksum);
    }
    for part in [
        include_str!("../../src/demo.rs"),
        include_str!("../../src/demo/plan.rs"),
        include_str!("../../src/demo/fresh.rs"),
        include_str!("../../src/runs.rs"),
        include_str!("../../src/payroll.rs"),
        include_str!("../../src/wps.rs"),
        include_str!("../../src/leave.rs"),
        include_str!("../../engine/src/payslip.rs"),
        include_str!("../../engine/src/rules.rs"),
        include_str!("../../engine/src/leave.rs"),
        include_str!("../../engine/src/gratuity.rs"),
        include_str!("../../engine/src/sif.rs"),
        include_str!("../../engine/src/settlement.rs"),
    ] {
        h.update(part.as_bytes());
    }
    format!("ratib_template_{}", &hex::encode(h.finalize())[..16])
}

async fn template() -> &'static str {
    TEMPLATE
        .get_or_init(|| async {
            let name = template_name();
            let mut admin = admin().await;
            let ready: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                .bind(&name)
                .fetch_one(&mut admin)
                .await
                .unwrap();
            let complete = ready && {
                let pool = db::connect(&with_database(&admin_url(), &name), 1).await.unwrap();
                let done: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_tables WHERE tablename = 'seed_done')")
                    .fetch_one(&pool)
                    .await
                    .unwrap_or(false);
                pool.close().await;
                done
            };
            if !complete {
                let old: Vec<String> = sqlx::query_scalar("SELECT datname FROM pg_database WHERE datname LIKE 'ratib_template_%'")
                    .fetch_all(&mut admin)
                    .await
                    .unwrap();
                for o in old {
                    sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS \"{o}\" WITH (FORCE)"))).execute(&mut admin).await.unwrap();
                }
                sqlx::query(AssertSqlSafe(format!(
                    "CREATE DATABASE \"{name}\" TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER icu ICU_LOCALE 'und' LOCALE 'C'"
                )))
                .execute(&mut admin)
                .await
                .unwrap();
                let pool = db::connect(&with_database(&admin_url(), &name), 4).await.unwrap();
                db::MIGRATOR.run(&pool).await.unwrap();
                demo::fresh::write(&pool, Config::for_tests().today()).await.expect("the demo seed failed");
                sqlx::query("CREATE TABLE seed_done ()").execute(&pool).await.unwrap();
                pool.close().await;
            }
            name
        })
        .await
}

/// A signed-in person: a user of the demo, or one made for a test.
#[derive(Clone, Debug)]
pub struct Person {
    pub id: Uuid,
    pub email: String,
    pub token: String,
    pub employee_id: Option<Uuid>,
}

pub struct World {
    pub config: Config,
    pub db: PgPool,
    pub servers: Vec<Server>,
    pub http: reqwest::Client,
    name: String,
}

pub const AISHA: &str = "aisha.rahman@qandeel.demo";
pub const ROHAN: &str = "rohan.mehta@qandeel.demo";
pub const OMAR: &str = "omar.haddad@qandeel.demo";
pub const LAYLA: &str = "layla.mansour@qandeel.demo";
pub const PRIYA: &str = "priya.nair@qandeel.demo";
pub const DANIEL: &str = "daniel.okafor@audit.demo";

impl World {
    /// The demo, one server with one job worker.
    pub async fn demo() -> Self {
        Self::with(Config::for_tests(), 1).await
    }

    pub async fn with(config: Config, servers: usize) -> Self {
        let template = template().await;
        let name = format!("test_{}", Uuid::new_v4().simple());
        {
            let _turn = CLONING.lock().await;
            let mut admin = admin().await;
            sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\" STRATEGY FILE_COPY")))
                .execute(&mut admin)
                .await
                .unwrap();
        }
        let url = with_database(&admin_url(), &name);
        let pool = db::connect(&url, 8).await.unwrap();
        let mut world = Self { config, db: pool, servers: Vec::new(), http: client(), name };
        for _ in 0..servers {
            world.add_server().await;
        }
        world
    }

    /// Another server process on the same database, with its own connections and job workers.
    pub async fn add_server(&mut self) {
        let url = with_database(&admin_url(), &self.name);
        let pool = db::connect(&url, 8).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        self.servers.push(Server::start(self.config.clone(), pool, listener).await.unwrap());
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.servers[0].address)
    }

    /// Signs in without the password: a session and an access token, as `/api/auth/login` would give.
    pub async fn person(&self, email: &str) -> Person {
        let (id, employee_id): (Uuid, Option<Uuid>) = sqlx::query_as("SELECT id, employee_id FROM users WHERE email = $1")
            .bind(email)
            .fetch_one(&self.db)
            .await
            .unwrap_or_else(|_| panic!("no user {email}"));
        let session = auth::start_session(&self.db, &self.config, id).await.unwrap();
        let (token, _) = auth::access_token(&self.config, id, session.family).unwrap();
        Person { id, email: email.to_owned(), token, employee_id }
    }

    /// A new user with the given roles, on the payroll as `employee` (an employee number) when given.
    pub async fn user(&self, email: &str, roles: &[&str], employee_no: Option<&str>) -> Person {
        let employee: Option<Uuid> = match employee_no {
            Some(no) => {
                Some(sqlx::query_scalar("SELECT id FROM employees WHERE employee_no = $1").bind(no).fetch_one(&self.db).await.unwrap())
            }
            None => None,
        };
        let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
        sqlx::query("INSERT INTO users (id, email, name, name_ar, roles, employee_id, password_hash) VALUES ($1, $2, $3, $3, $4, $5, 'x')")
            .bind(Uuid::now_v7())
            .bind(email)
            .bind(format!("Test {email}"))
            .bind(&roles)
            .bind(employee)
            .execute(&self.db)
            .await
            .unwrap();
        self.person(email).await
    }

    pub async fn call(&self, who: Option<&Person>, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = self.http.request(method, self.url(path));
        if let Some(who) = who {
            request = request.bearer_auth(&who.token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        read(request.send().await.unwrap()).await
    }

    pub async fn get(&self, who: &Person, path: &str) -> (StatusCode, Value) {
        self.call(Some(who), Method::GET, path, None).await
    }

    pub async fn post(&self, who: &Person, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Some(who), Method::POST, path, Some(body)).await
    }

    /// The raw response, for files.
    pub async fn fetch(&self, who: &Person, path: &str) -> reqwest::Response {
        self.http.get(self.url(path)).bearer_auth(&who.token).send().await.unwrap()
    }

    /// The run of a month ("2026-12").
    pub async fn run_of(&self, period: &str) -> Uuid {
        sqlx::query_scalar("SELECT id FROM payroll_runs WHERE to_char(period, 'YYYY-MM') = $1")
            .bind(period)
            .fetch_one(&self.db)
            .await
            .unwrap_or_else(|_| panic!("no run for {period}"))
    }

    pub async fn employee(&self, name: &str) -> Uuid {
        sqlx::query_scalar("SELECT id FROM employees WHERE name = $1")
            .bind(name)
            .fetch_one(&self.db)
            .await
            .unwrap_or_else(|_| panic!("no {name}"))
    }

    pub async fn status(&self, run: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM payroll_runs WHERE id = $1").bind(run).fetch_one(&self.db).await.unwrap()
    }

    /// Calculates the run as HR and acknowledges its warnings: ready to submit.
    pub async fn prepare(&self, hr: &Person, run: Uuid) -> Value {
        let (status, outcome) = self.post(hr, &format!("/api/runs/{run}/calculate"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{outcome}");
        let warnings: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM run_issues WHERE run_id = $1 AND severity = 'warning' AND acknowledged_by IS NULL")
                .bind(run)
                .fetch_all(&self.db)
                .await
                .unwrap();
        if !warnings.is_empty() {
            let (status, body) = self
                .post(
                    hr,
                    &format!("/api/runs/{run}/acknowledge"),
                    json!({ "issues": warnings, "reason": "Checked with the site managers" }),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        outcome
    }

    /// From draft to approved: HR prepares and submits, finance approves.
    pub async fn approve(&self, hr: &Person, finance: &Person, run: Uuid) {
        self.prepare(hr, run).await;
        let (status, body) = self.post(hr, &format!("/api/runs/{run}/submit"), json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, body) = self.post(finance, &format!("/api/runs/{run}/approve"), json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    /// From approved to locked: files, the bank's answer, paid, locked.
    pub async fn pay_and_lock(&self, finance: &Person, run: Uuid) {
        let (status, files) = self.post(finance, &format!("/api/runs/{run}/wps"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{files}");
        for f in files.as_array().unwrap() {
            let id = f["id"].as_str().unwrap();
            let (status, answer) = self.post(finance, &format!("/api/wps/{id}/simulate"), json!({ "value_date": "2026-12-30" })).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            let (status, body) = self.post(finance, &format!("/api/wps/{id}/confirmation"), json!({ "content": answer["content"] })).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let (status, body) = self.post(finance, &format!("/api/runs/{run}/paid"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = self.post(finance, &format!("/api/runs/{run}/lock"), json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    /// Not in `Drop`, because it waits. A failed test leaves its database behind for a look.
    pub async fn end(self) {
        for server in self.servers {
            let pool = server.state.db.clone();
            server.stop().await;
            pool.close().await;
        }
        self.db.close().await;
        let mut admin = admin().await;
        let _ = sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", self.name))).execute(&mut admin).await;
    }
}

/// A migrated database with nothing in it, for what happens before any demo or user exists. Drop it with
/// [`drop_database`].
pub async fn empty_database() -> (PgPool, String) {
    let name = format!("empty_{}", Uuid::new_v4().simple());
    let mut admin = admin().await;
    sqlx::query(AssertSqlSafe(format!(
        "CREATE DATABASE \"{name}\" TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER icu ICU_LOCALE 'und' LOCALE 'C'"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    let pool = db::connect(&with_database(&admin_url(), &name), 8).await.unwrap();
    db::MIGRATOR.run(&pool).await.unwrap();
    (pool, name)
}

pub async fn drop_database(pool: PgPool, name: &str) {
    pool.close().await;
    let mut admin = admin().await;
    let _ = sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))).execute(&mut admin).await;
}

/// reqwest refuses to start without a TLS provider, although the tests speak plain HTTP to 127.0.0.1. Only the first
/// call installs it; the others find it there. ring is deprecated in rustls for lacking post-quantum key exchange,
/// which plain HTTP never uses.
#[allow(deprecated)]
fn tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A client without a cookie store, for tests that send cookies by hand.
pub fn plain_client() -> reqwest::Client {
    tls_provider();
    reqwest::Client::new()
}

pub fn client() -> reqwest::Client {
    tls_provider();
    reqwest::Client::builder().cookie_store(true).build().unwrap()
}

pub async fn read(response: reqwest::Response) -> (StatusCode, Value) {
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Money in JSON is a string with two decimals.
pub fn money(v: &Value) -> rust_decimal::Decimal {
    v.as_str().unwrap_or_else(|| panic!("not money: {v}")).parse().unwrap()
}
