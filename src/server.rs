use crate::{mcp, model::Admin, store::Store, web};
use anyhow::{Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Clone)]
pub struct App {
    pub(crate) db: Arc<Mutex<Store>>,
    pub(crate) sessions: Arc<Mutex<HashMap<String, mcp::Session>>>,
    wake: Arc<Notify>,
    origins: Vec<String>,
    pub(crate) secure: bool,
}
impl App {
    pub fn new(store: Store, addr: SocketAddr, origin: Option<String>) -> Result<Self> {
        let secure = origin.as_ref().is_some_and(|s| s.starts_with("https://"));
        let origins = if let Some(origin) = origin {
            let url = url::Url::parse(&origin)?;
            ensure!(
                url.origin().ascii_serialization() == origin
                    && (secure || (url.scheme() == "http" && addr.ip().is_loopback())),
                "use an exact HTTPS origin without trailing slash"
            );
            vec![origin]
        } else {
            ensure!(
                addr.ip().is_loopback(),
                "non-loopback requires --origin https://your-proxy-host"
            );
            vec![
                format!("http://{addr}"),
                format!("http://localhost:{}", addr.port()),
            ]
        };
        Ok(Self {
            db: Arc::new(Mutex::new(store)),
            sessions: Default::default(),
            wake: Default::default(),
            origins,
            secure,
        })
    }
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || f(&mut db.lock().expect("db lock"))).await?
    }
    pub(crate) async fn change<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let result = self.run(f).await;
        self.wake.notify_one();
        result
    }
    pub fn worker(&self) -> tokio::task::JoinHandle<()> {
        let app = self.clone();
        tokio::spawn(async move {
            let indexing = async {
                loop {
                    let db = app.db.clone();
                    match tokio::task::spawn_blocking(move || crate::intelligence::index_step(&db))
                        .await
                    {
                        Ok(Ok(true)) => {
                            app.wake.notify_one();
                            continue;
                        }
                        Ok(Ok(false)) => (),
                        _ => eprintln!(
                            "index refresh failed. Check source permissions, provider configuration and budget"
                        ),
                    }
                    tokio::time::sleep(Duration::from_millis(450)).await;
                }
            };
            let scoring = async {
                loop {
                    let db = app.db.clone();
                    match tokio::task::spawn_blocking(move || crate::worker::background_step(&db))
                        .await
                    {
                        Ok(Ok(true)) => {
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Ok(Ok(false)) => {
                            let _ =
                                tokio::time::timeout(Duration::from_secs(2), app.wake.notified())
                                    .await;
                        }
                        e => {
                            eprintln!("worker retry: {e:?}");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    }
                }
            };
            tokio::join!(scoring, indexing);
        })
    }
    pub fn router(&self) -> Router {
        Router::new()
            .route("/health", get(|| async { "ok" }))
            .route("/api/admin", post(admin))
            .route("/mcp", post(mcp::rpc).get(mcp::stream).delete(mcp::close))
            .merge(web::router())
            .layer(DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), guard))
            .with_state(self.clone())
    }
}
async fn guard(State(app): State<App>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = header(headers, "host");
    let origin = header(headers, "origin");
    let valid = app.origins.iter().any(|o| {
        o.split_once("://").unwrap().1 == host && (origin == o || !headers.contains_key("origin"))
    });
    if !valid
        || headers.get_all("origin").iter().count() > 1
        || (req.method() == "POST"
            && matches!(req.uri().path(), "/login" | "/manage" | "/logout")
            && origin.is_empty())
    {
        return (StatusCode::FORBIDDEN, "Invalid Host or Origin").into_response();
    }
    let mut res = next.run(req).await;
    for (name, value) in [
        ("cache-control", "no-store"),
        (
            "content-security-policy",
            "default-src 'none'; style-src 'self'; font-src 'self'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
    ] {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}
pub fn header<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}
pub fn bearer(h: &HeaderMap) -> String {
    header(h, "authorization")
        .strip_prefix("Bearer ")
        .unwrap_or_default()
        .into()
}
pub fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("www-authenticate", "Bearer")],
        "Invalid or inactive credential",
    )
        .into_response()
}
pub fn error(e: anyhow::Error) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":e.to_string()})),
    )
        .into_response()
}
pub fn admin_only(who: crate::store::Identity) -> Result<()> {
    if !who.is_admin() {
        bail!("admin required")
    }
    Ok(())
}
async fn admin(State(app): State<App>, h: HeaderMap, Json(cmd): Json<Admin>) -> Response {
    let token = bearer(&h);
    let feedback = matches!(cmd, Admin::Feedback(_) | Admin::FeedbackStatus { .. });
    let call = move |s: &mut Store| -> Result<Option<Value>> {
        let Ok(identity) = s.auth(&token) else {
            return Ok(None);
        };
        if !identity.is_admin() {
            return Ok(None);
        }
        s.admin(cmd).map(Some)
    };
    let result = if feedback {
        app.run(call).await
    } else {
        app.change(call).await
    };
    match result {
        Ok(Some(mut v)) => {
            // HTTP status and inspect have no renamed operation to signal the
            // caller's generation. Keep the old fields for unversioned clients.
            if header(&h, "x-swarm-feed-format") != "feeds" {
                if let Some(feeds) = v.get("feeds").cloned() {
                    v["boards"] = feeds;
                }
                for (list, canonical, alias) in
                    [("agents", "feed", "board"), ("hosts", "feeds", "boards")]
                {
                    if let Some(items) = v.get_mut(list).and_then(Value::as_array_mut) {
                        for item in items {
                            item[alias] = item[canonical].clone();
                        }
                    }
                }
            }
            Json(v).into_response()
        }
        Ok(None) => unauthorized(),
        Err(e) => error(e),
    }
}
