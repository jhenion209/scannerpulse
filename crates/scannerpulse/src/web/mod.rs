//! `scannerpulse web`: the HTTP interface. It reads the database and the
//! archive and never writes to the archive, so any number of hosts can run it
//! side by side behind a load balancer.

mod admin;
mod audio;
pub mod auth;
mod calls;
pub mod client;
mod data;
mod edit;
mod embedded;
mod error;
mod info;
mod jobs;
mod needs;
mod rating;
mod recorders;
mod storage;
mod timeline;

/// The jobs the admin page and `jobs list` show.
pub use jobs::LISTED as JOBS_LISTED;
pub mod live;
pub mod oidc;
mod sheet;
mod transcription;
pub mod viewers;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions};

pub use error::ApiError;

/// The exports, of either kind, that may run at once on this host.
pub const EXPORTS: usize = 2;
/// The password sign-ins that may hash at once on this host.
pub const SIGN_INS: usize = 4;

/// How long `/healthz` waits for the database before it answers 503.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(4);

/// What `web` reads from the environment until the host configuration file
/// exists.
#[derive(Clone)]
pub struct Config {
    pub database: PgConnectOptions,
    pub listen: SocketAddr,
    /// The frontend's built files, served for every path the API does not take.
    pub static_dir: Option<PathBuf>,
    /// The host's name in the Active Viewers list.
    pub host: String,
    /// The OIDC client's secret; secrets never go in the database.
    pub oidc_secret: Option<String>,
    /// The certificate and key `web` serves HTTPS with; without them it
    /// serves plain HTTP, on a loopback address only.
    pub tls: Option<Tls>,
    /// What the settings file says of this machine, for the admin page.
    pub machine: Machine,
    /// Every database node, when there is more than one: the web works on
    /// the primary.
    pub nodes: Vec<crate::primary::Node>,
    /// Where Let's Encrypt's account and certificate are kept.
    pub acme_dir: PathBuf,
}

/// What this machine's settings file says of it, for the admin page's
/// "This machine". The admin API shows no secret from it: only whether a
/// push address is set, and never the Cloudflare token `acme` holds.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    /// The certificate served.
    pub cert: Option<PathBuf>,
    /// Where the backups go (SCANNERPULSE_BACKUPS); none with a database
    /// the person runs.
    pub backups: Option<PathBuf>,
    /// The backup kinds with a push address.
    pub pushes: Vec<&'static str>,
    /// Let's Encrypt, when it gives the certificate.
    pub acme: Option<crate::acme::Settings>,
    /// The install's layout file (setup's, beside its plan); none on one
    /// machine alone.
    pub layout: Option<PathBuf>,
    /// The database machines the settings name (SCANNERPULSE_DATABASE_HOSTS).
    pub nodes: Vec<crate::primary::Node>,
}

/// A certificate and its private key, as PEM files.
#[derive(Clone, Debug)]
pub struct Tls {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// ScannerPulse serves plain HTTP only on this machine's own loopback
/// address, where a browser treats the page as secure and keeps the session's
/// `Secure` cookie; on any other address it serves HTTPS.
pub fn check_listen(listen: SocketAddr, tls: bool) -> Result<(), String> {
    if tls || listen.ip().is_loopback() {
        Ok(())
    } else {
        Err(format!(
            "SCANNERPULSE_WEB_LISTEN is {listen}, an address other machines reach: \
             ScannerPulse serves HTTPS there; set SCANNERPULSE_TLS_CERT and \
             SCANNERPULSE_TLS_KEY (scannerpulse cert make writes a pair)"
        ))
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("database", &self.database)
            .field("listen", &self.listen)
            .field("static_dir", &self.static_dir)
            .field("host", &self.host)
            .field(
                "oidc_secret",
                &self.oidc_secret.as_ref().map(|_| "<hidden>"),
            )
            .field("tls", &self.tls)
            .field("machine", &self.machine)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Config, String> {
        let url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set")?;
        let database = url
            .parse::<PgConnectOptions>()
            .map_err(|error| format!("DATABASE_URL is not a database URL: {error}"))?;
        let listen = std::env::var("SCANNERPULSE_WEB_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:8080".to_string());
        let listen = listen.parse().map_err(|_| {
            format!(
                "SCANNERPULSE_WEB_LISTEN is {listen:?}: write an address such as 127.0.0.1:8080"
            )
        })?;
        let static_dir = std::env::var_os("SCANNERPULSE_WEB_STATIC").map(PathBuf::from);
        let host = std::env::var("SCANNERPULSE_HOST")
            .or_else(|_| {
                std::fs::read_to_string("/proc/sys/kernel/hostname").map(|n| n.trim().to_string())
            })
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "web".to_string());
        let oidc_secret = std::env::var("SCANNERPULSE_OIDC_CLIENT_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty());
        let path = |name| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let tls = tls_pair(path("SCANNERPULSE_TLS_CERT"), path("SCANNERPULSE_TLS_KEY"))?;
        let acme = crate::acme::Settings::from_env()?;
        if acme.is_some() && tls.is_none() {
            return Err("SCANNERPULSE_ACME needs SCANNERPULSE_TLS_CERT and SCANNERPULSE_TLS_KEY: the certificate served until Let's Encrypt's arrives".into());
        }
        let machine = Machine {
            acme,
            cert: tls.as_ref().map(|t| t.cert.clone()),
            backups: path("SCANNERPULSE_BACKUPS"),
            pushes: crate::backup::KINDS
                .into_iter()
                .filter(|kind| {
                    crate::backup::push_var(kind)
                        .and_then(std::env::var_os)
                        .is_some_and(|url| !url.is_empty())
                })
                .collect(),
            layout: Some(PathBuf::from(crate::layout::PATH)),
            nodes: crate::primary::from_env()?,
        };
        Ok(Config {
            database,
            listen,
            static_dir,
            host,
            oidc_secret,
            tls,
            machine,
            nodes: crate::primary::from_env()?,
            acme_dir: PathBuf::from(crate::acme::STATE),
        })
    }
}

/// What every handler can reach.
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    /// The exact counts that may run at once on this host.
    pub exact_counts: Arc<tokio::sync::Semaphore>,
    /// The frontend's built files; `None` serves none.
    pub static_dir: Option<PathBuf>,
    /// The host's live feed: every open page listens to it.
    pub live: live::Feed,
    /// Becomes `true` when the host stops; every open live page then closes.
    pub shutdown: tokio::sync::watch::Sender<bool>,
    /// The exports that may run at once on this host.
    pub exports: Arc<tokio::sync::Semaphore>,
    /// The password sign-ins hashing now on this host.
    pub sign_ins: Arc<tokio::sync::Semaphore>,
    /// This host's name in the viewers' rows.
    pub host: String,
    /// The OIDC client's secret, when sign-in through the provider is set up.
    pub oidc_secret: Option<String>,
    /// Asks the OIDC provider; it follows no redirect.
    pub http: reqwest::Client,
    /// The pages this host holds open.
    pub viewers: viewers::Open,
    /// Each address's transcript saves in its current minute.
    pub saves: edit::Saves,
    /// Each address's star ratings in its current minute.
    pub ratings: edit::Saves,
    /// The traffic report, with the time it was made and the time zone it
    /// was made for.
    pub traffic:
        Arc<tokio::sync::Mutex<Option<(std::time::Instant, chrono_tz::Tz, serde_json::Value)>>>,
    /// The filter choices, with the time they were read.
    pub filters: Arc<tokio::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>>,
    /// The storage locations' counts, kept a while: counting reads every call.
    pub storage_counts: storage::KeptCounts,
    /// What the settings file says of this machine.
    pub machine: Machine,
    /// The certificate served, over HTTPS.
    pub certs: Option<Arc<crate::acme::Certs>>,
    /// Let's Encrypt's last renewal, when it gives the certificate.
    pub renewal: Arc<std::sync::Mutex<crate::acme::Renewal>>,
}

impl AppState {
    pub fn new(pool: PgPool) -> AppState {
        AppState {
            pool,
            exact_counts: Arc::new(tokio::sync::Semaphore::new(calls::EXACT_COUNTS)),
            filters: Arc::new(tokio::sync::Mutex::new(None)),
            traffic: Arc::new(tokio::sync::Mutex::new(None)),
            storage_counts: Arc::new(tokio::sync::Mutex::new(None)),
            saves: edit::Saves::default(),
            ratings: edit::Saves::default(),
            host: "web".to_string(),
            oidc_secret: None,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
            viewers: viewers::Open::default(),
            exports: Arc::new(tokio::sync::Semaphore::new(EXPORTS)),
            sign_ins: Arc::new(tokio::sync::Semaphore::new(SIGN_INS)),
            live: live::feed(),
            shutdown: tokio::sync::watch::channel(false).0,
            static_dir: None,
            machine: Machine::default(),
            certs: None,
            renewal: Arc::default(),
        }
    }
}

/// The routes, without the listener: the tests call it directly.
pub fn router(state: AppState) -> Router {
    let files = state.static_dir.clone();
    let routes = Router::new()
        .route("/health", get(health))
        .route("/healthz", get(healthz))
        .route("/api/calls", get(calls::list))
        .route("/api/calls/{id}", get(info::call))
        .route("/api/calls/{id}/transcript", patch(edit::save))
        .route(
            "/api/calls/{id}/rating",
            put(rating::put).delete(rating::clear),
        )
        .route("/api/filters", get(info::filters))
        .route("/api/favorites", get(info::favorites))
        .route("/api/status", get(info::status))
        .route("/api/labels/todo", get(info::labels_todo))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/me", get(auth::me))
        .route("/api/auth/methods", get(auth::methods))
        .route("/api/auth/oidc", get(oidc::start))
        .route("/api/auth/oidc/callback", get(oidc::callback))
        .route(
            "/api/admin/accounts",
            get(admin::accounts_list).post(admin::accounts_add),
        )
        .route(
            "/api/admin/accounts/{login}/password",
            post(admin::accounts_password),
        )
        .route(
            "/api/admin/accounts/{login}/disable",
            post(admin::accounts_disable),
        )
        .route(
            "/api/admin/accounts/{login}/role",
            axum::routing::put(admin::accounts_role),
        )
        .route(
            "/api/admin/accounts/{login}/functions/{function}",
            axum::routing::put(admin::function_on).delete(admin::function_off),
        )
        .route("/api/admin/settings", get(admin::settings_list))
        .route("/api/admin/viewers", get(viewers::list))
        .route("/api/admin/rescan", post(admin::rescan))
        .route("/api/admin/status", get(admin::status))
        .route("/api/admin/machine", get(admin::machine))
        .route("/api/admin/layout", get(admin::layout))
        .route("/api/admin/convert", get(admin::convert))
        .route("/api/admin/updates", get(admin::updates))
        .route("/api/admin/helper", post(admin::helper))
        .route("/api/admin/reports/traffic", get(admin::traffic))
        .route("/api/admin/talkgroups", get(transcription::talkgroups))
        .route(
            "/api/admin/talkgroups/transcribe",
            axum::routing::put(transcription::transcribe_many),
        )
        .route(
            "/api/admin/talkgroups/{id}/transcribe",
            axum::routing::put(transcription::transcribe),
        )
        .route(
            "/api/admin/talkgroups/streets",
            axum::routing::put(transcription::streets_many),
        )
        .route(
            "/api/admin/talkgroups/{id}/streets",
            axum::routing::put(transcription::streets),
        )
        .route("/api/admin/queue/retry", post(transcription::retry_failed))
        .route(
            "/api/admin/recorders",
            get(recorders::list).post(recorders::add),
        )
        .route(
            "/api/admin/recorders/{id}/{change}",
            post(recorders::change),
        )
        .route("/api/admin/recorders/{id}/preview", get(recorders::preview))
        .route("/api/admin/names", get(recorders::waiting))
        .route("/api/admin/names/{decision}", post(recorders::decide_name))
        .route(
            "/api/admin/staging/{decision}",
            post(recorders::decide_system),
        )
        .route("/api/admin/storage", get(storage::list).post(storage::add))
        .route(
            "/api/admin/storage/move",
            get(storage::move_preview).post(storage::move_start),
        )
        .route(
            "/api/admin/storage/purge",
            get(storage::purge_preview).post(storage::purge_start),
        )
        .route(
            "/api/admin/storage/import/review",
            post(storage::import_review_start),
        )
        .route(
            "/api/admin/storage/import/review/{job}",
            get(storage::import_review),
        )
        .route("/api/admin/storage/import", post(storage::import_start))
        .route(
            "/api/admin/storage/consolidate",
            get(storage::consolidate_preview).post(storage::consolidate_start),
        )
        .route(
            "/api/admin/storage/{id}",
            axum::routing::delete(storage::remove),
        )
        .route("/api/admin/data/uncorrected", get(data::uncorrected))
        .route("/api/admin/talkgroups/{id}/rename", post(data::rename))
        .route(
            "/api/admin/talkgroups/{id}/correct",
            get(data::correct_preview).post(data::correct_start),
        )
        .route(
            "/api/admin/talkgroups/{id}/merge",
            get(data::merge_preview).post(data::merge_start),
        )
        .route(
            "/api/admin/talkgroups/{id}/purge",
            get(data::purge_preview).post(data::purge_start),
        )
        .route("/api/admin/asr/sets", get(transcription::sets))
        .route("/api/admin/asr/report", get(transcription::report))
        .route("/api/admin/jobs", get(jobs::list))
        .route(
            "/api/admin/jobs/queue",
            get(jobs::queue_preview).post(jobs::queue_start),
        )
        .route("/api/admin/jobs/asr-run", post(jobs::asr_start))
        .route("/api/admin/jobs/{id}", get(jobs::one))
        .route("/api/admin/jobs/{id}/stop", post(jobs::stop))
        .route(
            "/api/admin/favorites/{name}",
            axum::routing::put(admin::favorites_set).delete(admin::favorites_remove),
        )
        .route(
            "/api/admin/settings/{key}",
            axum::routing::put(admin::settings_set).delete(admin::settings_unset),
        )
        .route(
            "/api/admin/accounts/{login}/enable",
            post(admin::accounts_enable),
        )
        .route("/audio/{id}", get(audio::one))
        .route("/api/export/audio", post(audio::export))
        .route("/api/export/timeline", post(timeline::export))
        .route("/api/export/xlsx", get(sheet::export))
        .route("/api/live", get(live::socket))
        .route("/api/{*rest}", axum::routing::any(no_route))
        .with_state(state);
    // Every other path is the frontend's: a file it built, or its page,
    // which reads the path itself; from the folder when one is named,
    // otherwise from the files embedded at build time, by the same rules.
    let routes = match files {
        Some(dir) => {
            routes.fallback(move |method, uri| embedded::serve_folder(dir.clone(), method, uri))
        }
        None => routes.fallback(embedded::serve),
    };
    // Last, so that it also sees the answers no handler wrote: a refused
    // parameter, a wrong method, an unknown path, a range past the end.
    routes.layer(axum::middleware::map_response(json_errors))
}

/// The most of a plain error's text that is kept as its detail.
const ERROR_TEXT: usize = 1024;

/// Every error the API gives is `{"error", "detail"}`: an answer of 400 or
/// more that is not JSON becomes one, with its status and headers kept.
async fn json_errors(response: Response) -> Response {
    let json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"application/json"));
    let status = response.status();
    if status.as_u16() < 400 || json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let detail = match axum::body::to_bytes(body, ERROR_TEXT).await {
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        Err(_) => String::new(),
    };
    let error = status.canonical_reason().unwrap_or("error").to_lowercase();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = serde_json::json!({ "error": error, "detail": detail }).to_string();
    Response::from_parts(parts, Body::from(body))
}

async fn no_route() -> ApiError {
    ApiError::NotFound
}

/// Serves until `shutdown` completes.
pub async fn run(
    config: Config,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    check_listen(config.listen, config.tls.is_some())?;
    let pool = crate::primary::pool(
        &config.database,
        &config.nodes,
        PgPoolOptions::new()
            .max_connections(20)
            .acquire_timeout(Duration::from_secs(5)),
    );
    crate::settings::follow_syslog(pool.clone(), "scannerpulse-web");
    let mut state = AppState::new(pool);
    state.static_dir = config.static_dir;
    state.host = config.host;
    state.oidc_secret = config.oidc_secret;
    let handle = axum_server::Handle::new();
    // The certificate setup made or the one installed; Let's Encrypt's,
    // when kept, from the start, and renewed in the background.
    if let Some(tls) = &config.tls {
        let own = crate::cert::certified(&tls.cert, &tls.key)
            .map_err(|error| format!("cannot serve HTTPS: {error}"))?;
        let certs = Arc::new(crate::acme::Certs::new(Arc::new(own)));
        if let Some(acme) = config.machine.acme.clone() {
            let listening = handle.clone();
            crate::acme::start(
                acme,
                config.acme_dir,
                certs.clone(),
                state.renewal.clone(),
                async move {
                    listening.listening().await;
                },
            );
        }
        state.certs = Some(certs);
    }
    state.machine = config.machine;
    crate::layout::spawn_beat(
        state.pool.clone(),
        state.host.clone(),
        state.machine.layout.clone(),
    );
    live::spawn(state.pool.clone(), state.live.clone());
    viewers::spawn(state.clone());
    let stop_live = state.shutdown.clone();
    let certs = state.certs.clone();
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    let Some(certs) = certs else {
        let listener = tokio::net::TcpListener::bind(config.listen)
            .await
            .map_err(|error| format!("cannot listen on {}: {error}", config.listen))?;
        crate::log::info(format!("web listening on {}", config.listen));
        // Graceful shutdown waits for open connections, and a live page never
        // ends by itself: it is told to close first.
        return axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown.await;
                stop_live.send_replace(true);
            })
            .await
            .map_err(|error| error.to_string());
    };
    let rustls = axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(
        crate::acme::server_config(certs),
    ));
    let stopper = handle.clone();
    tokio::spawn(async move {
        shutdown.await;
        stop_live.send_replace(true);
        stopper.graceful_shutdown(Some(GRACE));
    });
    crate::log::info(format!("web listening on {} (HTTPS)", config.listen));
    axum_server::bind_rustls(config.listen, rustls)
        .handle(handle)
        .serve(app)
        .await
        .map_err(|error| format!("cannot serve on {}: {error}", config.listen))
}

/// How long a stopping HTTPS server waits for open requests.
const GRACE: Duration = Duration::from_secs(10);

/// The process is up.
async fn health() -> &'static str {
    "ok"
}

/// The database answers on a connection of its own within `HEALTH_TIMEOUT`,
/// and it is the primary: a standby cannot take a person's edit.
async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    let check = async {
        // The node the pool works on: the primary, after a failover too.
        let mut conn = PgConnection::connect_with(&state.pool.connect_options()).await?;
        let standby: bool = sqlx::query_scalar("SELECT pg_is_in_recovery()")
            .fetch_one(&mut conn)
            .await?;
        let _ = conn.close().await;
        Ok::<bool, sqlx::Error>(standby)
    };
    match tokio::time::timeout(HEALTH_TIMEOUT, check).await {
        Ok(Ok(false)) => (StatusCode::OK, "ok"),
        Ok(Ok(true)) => (StatusCode::SERVICE_UNAVAILABLE, "the database is a standby"),
        Ok(Err(_)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the database does not answer",
        ),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "the database is too slow"),
    }
}

/// The certificate and its key: both set, or neither (plain HTTP).
fn tls_pair(cert: Option<PathBuf>, key: Option<PathBuf>) -> Result<Option<Tls>, String> {
    match (cert, key) {
        (Some(cert), Some(key)) => Ok(Some(Tls { cert, key })),
        (None, None) => Ok(None),
        _ => Err("set both SCANNERPULSE_TLS_CERT and SCANNERPULSE_TLS_KEY, or neither".into()),
    }
}

#[cfg(test)]
mod tls_tests {
    use super::tls_pair;
    use std::path::PathBuf;

    #[test]
    fn a_certificate_and_its_key_are_set_together_or_not_at_all() {
        let p = |s: &str| Some(PathBuf::from(s));
        assert!(tls_pair(p("/c.pem"), p("/c.key")).unwrap().is_some());
        assert!(tls_pair(None, None).unwrap().is_none());
        for (c, k) in [(p("/c.pem"), None), (None, p("/c.key"))] {
            assert_eq!(
                tls_pair(c, k).unwrap_err(),
                "set both SCANNERPULSE_TLS_CERT and SCANNERPULSE_TLS_KEY, or neither"
            );
        }
    }
}
