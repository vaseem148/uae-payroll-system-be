//! Puts the parts together: state, routes, layers, the job workers, start and orderly stop.

use crate::{
    config::Config,
    demo::fresh::{self, Gate},
    error::{AppError, Result},
    http::{admin, payroll, people, session, undo},
    jobs, users,
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use sqlx::PgPool;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::CompressionLayer,
    cors::CorsLayer,
    set_header::SetResponseHeaderLayer,
    trace::{DefaultOnResponse, TraceLayer},
};
use utoipa::{
    OpenApi, ToSchema,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};
use utoipa_scalar::{Scalar, Servable};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: Arc<Config>,
    /// Closed while the demo writes its story again.
    pub gate: Arc<Gate>,
}

/// A running server process with its job workers.
pub struct Server {
    pub state: AppState,
    pub address: SocketAddr,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Server {
    pub async fn start(config: Config, db: PgPool, listener: TcpListener) -> anyhow::Result<Self> {
        let state = AppState { config: Arc::new(config), db, gate: Arc::new(Gate::default()) };
        let address = listener.local_addr()?;
        let stop = CancellationToken::new();
        let tasks = TaskTracker::new();
        if state.config.demo {
            // Decided before the first request: a story that is out of date is never served.
            let first = fresh::at_start(&state).await;
            tasks.spawn(fresh::watch(state.clone(), first, stop.clone()));
        } else {
            // The statutory rule sets are the same for every company: they come with the program.
            let added = crate::payroll::install_rule_sets(&mut *state.db.acquire().await?).await?;
            if added > 0 {
                tracing::info!(added, "rule sets added");
            }
            users::first_user(&state.db, state.config.first_user.as_ref()).await?;
        }
        for n in 0..state.config.workers {
            tasks.spawn(jobs::work(state.clone(), format!("{}:{n}", address.port()), stop.clone()));
        }
        let app = router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let ending = stop.clone();
        tasks.spawn(async move {
            let served = axum::serve(listener, app).with_graceful_shutdown(async move { ending.cancelled().await });
            if let Err(e) = served.await {
                tracing::error!(error = %e, "the server stopped");
            }
        });
        Ok(Self { state, address, stop, tasks })
    }

    /// Requests that have begun are finished, workers finish their job, then this ends.
    pub async fn stop(self) {
        self.stop.cancel();
        self.tasks.close();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.tasks.wait()).await;
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Ratib API",
        description = "UAE payroll: exact salary maths with an explanation for every number, maker-checker runs that lock once paid, WPS salary files, payslip PDFs.\n\nMoney is a string with at most two decimals (AED), in requests and answers; days are \"YYYY-MM-DD\", months \"YYYY-MM\", and \"today\" is the day in the UAE. Errors are `application/problem+json` with a stable `code`; besides the statuses listed with an endpoint, any of them can answer 401 (no token, or an old one), 403 (not for this role), 408, 413, 422 (also for a parameter that does not exist) and 503 (the database does not answer). While the demo writes its story again, every endpoint except `/api/health` answers 503 with the code `demo_rebuilding` and a Retry-After header. Not legal advice: every statutory value is in a versioned rule set with its source, see `/api/rules`.",
        license(name = "MIT")
    ),
    components(schemas(ratib_engine::Unit)),
    tags(
        (name = "session", description = "Signing in and out"),
        (name = "payroll", description = "Runs: draft → calculated → in review → approved → paid → locked"),
        (name = "wps", description = "Wage Protection System salary files"),
        (name = "people", description = "Employees, contracts and payroll inputs"),
        (name = "leave", description = "Leave and public holidays"),
        (name = "portal", description = "The employee's own payslips, leave and letters"),
        (name = "documents", description = "PDFs, made by the job queue"),
        (name = "reports", description = "Dashboard and reports"),
        (name = "audit", description = "The hash-chained audit log"),
    )
)]
struct ApiDoc;

/// The longest that a request may take: the calculation of a big company takes a few seconds.
const PATIENCE: Duration = Duration::from_secs(60);

/// The router and its OpenAPI document. `openapi()` alone writes the document for the web app's client.
pub fn routes() -> (Router<AppState>, utoipa::openapi::OpenApi) {
    let (api, mut doc) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health))
        .routes(routes!(session::login))
        .routes(routes!(session::demo))
        .routes(routes!(session::refresh))
        .routes(routes!(session::logout))
        .routes(routes!(session::me))
        .routes(routes!(admin::dashboard))
        .routes(routes!(payroll::list, payroll::create))
        .routes(routes!(payroll::detail))
        .routes(routes!(payroll::calculate))
        .routes(routes!(payroll::acknowledge))
        .routes(routes!(payroll::acknowledge_many))
        .routes(routes!(payroll::submit))
        .routes(routes!(payroll::approve))
        .routes(routes!(payroll::send_back))
        .routes(routes!(payroll::make_wps))
        .routes(routes!(payroll::mark_paid))
        .routes(routes!(payroll::lock))
        .routes(routes!(payroll::reopen))
        .routes(routes!(payroll::repay))
        .routes(routes!(payroll::corrections))
        .routes(routes!(payroll::close_correction))
        .routes(routes!(payroll::payslips))
        .routes(routes!(payroll::payslip))
        .routes(routes!(payroll::my_payslips))
        .routes(routes!(payroll::download_wps))
        .routes(routes!(payroll::simulate))
        .routes(routes!(payroll::confirm))
        .routes(routes!(payroll::compliance))
        .routes(routes!(payroll::queue_import, payroll::list_imports))
        .routes(routes!(payroll::job))
        .routes(routes!(people::list, people::create))
        .routes(routes!(people::detail))
        .routes(routes!(people::organisation))
        .routes(routes!(people::add_contract))
        .routes(routes!(people::exit, undo::cancel_exit))
        .routes(routes!(undo::change_bank))
        .routes(routes!(undo::remove_time))
        .routes(routes!(undo::remove_item))
        .routes(routes!(undo::remove_advance))
        .routes(routes!(people::add_time))
        .routes(routes!(people::add_item))
        .routes(routes!(people::add_advance))
        .routes(routes!(people::leave_list))
        .routes(routes!(people::request_leave))
        .routes(routes!(people::enter_leave))
        .routes(routes!(people::decide_leave))
        .routes(routes!(people::cancel_leave))
        .routes(routes!(people::withdraw_leave))
        .routes(routes!(people::my_balance))
        .routes(routes!(people::balance))
        .routes(routes!(people::holidays, people::set_holiday))
        .routes(routes!(people::remove_holiday))
        .routes(routes!(people::request_document))
        .routes(routes!(people::my_documents))
        .routes(routes!(people::download_document))
        .routes(routes!(people::what_if))
        .routes(routes!(admin::register))
        .routes(routes!(admin::cost))
        .routes(routes!(admin::provisions))
        .routes(routes!(admin::journal))
        .routes(routes!(admin::audit_log))
        .routes(routes!(admin::verify))
        .routes(routes!(admin::rules))
        .layer(DefaultBodyLimit::max(3 * 1024 * 1024))
        .split_for_parts();
    doc.components.get_or_insert_with(Default::default).add_security_scheme(
        "bearer",
        SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).bearer_format("JWT").build()),
    );
    (api, doc)
}

pub fn openapi() -> utoipa::openapi::OpenApi {
    routes().1
}

pub fn router(state: AppState) -> Router {
    let (api, doc) = routes();
    let origins: Vec<HeaderValue> = state.config.web_origins.iter().filter_map(|o| o.parse().ok()).collect();
    let cors = CorsLayer::new()
        .allow_origin(origins)
        .allow_credentials(true)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .max_age(Duration::from_secs(3600));
    let set = |name: HeaderName, value: &'static str| SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value));
    let api = api
        .layer(middleware::from_fn_with_state(state.clone(), gatekeeper))
        .layer(CompressionLayer::new())
        // Salaries, account numbers, sessions: nothing of it stays in a browser's or a proxy's cache.
        .layer(set(header::CACHE_CONTROL, "private, no-store"))
        .layer(set(header::CONTENT_SECURITY_POLICY, "default-src 'none'; frame-ancestors 'none'"));
    Router::new()
        .merge(api)
        .merge(Scalar::with_url("/api/docs", doc.clone()))
        .route("/api/openapi.json", get(move || async move { Json(doc) }))
        .fallback(|| async { AppError::not_found() })
        .method_not_allowed_fallback(|| async {
            AppError::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "This address does not take this method.")
        })
        .layer(set(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(set(header::REFERRER_POLICY, "no-referrer"))
        .layer(set(header::X_FRAME_OPTIONS, "DENY"))
        .layer(set(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"))
        .layer(cors)
        .layer(CatchPanicLayer::custom(|_: Box<dyn std::any::Any + Send>| {
            use axum::response::IntoResponse;
            AppError::Internal(anyhow::anyhow!("a handler panicked")).into_response()
        }))
        .layer(
            // The route only: ids and query strings do not belong in a log.
            TraceLayer::new_for_http()
                .make_span_with(|request: &axum::http::Request<_>| {
                    let route = request.extensions().get::<axum::extract::MatchedPath>().map(|p| p.as_str());
                    tracing::info_span!("http", method = %request.method(), route = route.unwrap_or("-"))
                })
                .on_response(DefaultOnResponse::new().level(tracing::Level::DEBUG)),
        )
        .with_state(state)
}

/// Every request but the health check holds a pass of the gate while it runs; while the demo is written again the
/// answer is 503 `demo_rebuilding`. A request that takes too long is given up with 408.
async fn gatekeeper(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if request.uri().path() == "/api/health" {
        return next.run(request).await;
    }
    match state.gate.pass().await {
        Some(_pass) => tokio::time::timeout(PATIENCE, next.run(request)).await.unwrap_or_else(|_| {
            AppError::new(StatusCode::REQUEST_TIMEOUT, "timeout", "This took too long. Try again in a moment.").into_response()
        }),
        None => AppError::rebuilding().into_response(),
    }
}

#[derive(Serialize, ToSchema)]
struct Health {
    /// "ok", or "rebuilding" while the demo writes its story again (then every other endpoint answers 503).
    status: &'static str,
    version: &'static str,
    jobs_waiting: i64,
}

/// Answers when the database answers.
#[utoipa::path(get, path = "/api/health", tag = "session", responses((status = 200, body = Health)))]
async fn health(State(state): State<AppState>) -> Result<Json<Health>> {
    if state.gate.is_closed() {
        return Ok(Json(Health { status: "rebuilding", version: env!("CARGO_PKG_VERSION"), jobs_waiting: 0 }));
    }
    let waiting = sqlx::query_scalar!(r#"SELECT count(*) AS "n!" FROM jobs WHERE status = 'queued'"#).fetch_one(&state.db).await?;
    Ok(Json(Health { status: "ok", version: env!("CARGO_PKG_VERSION"), jobs_waiting: waiting }))
}

/// Address of the caller, for the limits on signing in. Behind a proxy it is the entry that our own proxy added:
/// the ones before it are written by the caller and prove nothing.
pub struct ClientIp(pub IpAddr);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::from([127, 0, 0, 1]), |c| c.0.ip());
        let hops = state.config.proxy_hops;
        if hops == 0 {
            return Ok(Self(peer));
        }
        let forwarded = parts.headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or_default();
        Ok(Self(forwarded.rsplit(',').nth(hops - 1).and_then(|ip| ip.trim().parse().ok()).unwrap_or(peer)))
    }
}
