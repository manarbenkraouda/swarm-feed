//! Strict HTTP contract fixture. Its scripted probabilities are never a quality metric.
#![allow(dead_code)]
use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use swarm_feed::{
    provider::{BATCH, DEFAULT_EMBED, Engine},
    store::Store,
};
use tokio::sync::oneshot;
#[derive(Default)]
pub struct Script {
    pub expect_safety_retention: AtomicBool,
    pub calls: Mutex<Vec<(String, Value)>>,
    pub fail: AtomicUsize,
    pub mode: Mutex<String>,
    pub barrier: Mutex<Option<Arc<std::sync::Barrier>>>,
    pub violations: AtomicUsize,
}
pub struct Mock {
    pub addr: SocketAddr,
    pub script: Arc<Script>,
    _stop: oneshot::Sender<()>,
}
impl Mock {
    pub fn new() -> Self {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        socket.set_nonblocking(true).unwrap();
        let script = Arc::new(Script::default());
        let state = script.clone();
        let (stop, rx) = oneshot::channel();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let app = Router::new()
                        .route("/api/v1/embeddings", post(handler))
                        .route("/api/alpha/decisions", post(handler))
                        .fallback(|State(s): State<Arc<Script>>| async move {
                            s.violations.fetch_add(1, Ordering::Relaxed);
                            StatusCode::NOT_FOUND
                        })
                        .with_state(state);
                    axum::serve(tokio::net::TcpListener::from_std(socket).unwrap(), app)
                        .with_graceful_shutdown(async {
                            let _ = rx.await;
                        })
                        .await
                        .unwrap();
                })
        });
        Self {
            addr,
            script,
            _stop: stop,
        }
    }
    pub fn engine(&self) -> Arc<Engine> {
        Arc::new(Engine::mock(self.addr, DEFAULT_EMBED, 100_000).unwrap())
    }
    pub fn count(&self, endpoint: &str) -> usize {
        self.script
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.ends_with(endpoint))
            .count()
    }
    pub fn mode(&self, m: &str) {
        *self.script.mode.lock().unwrap() = m.into();
    }
    pub fn verify(&self) {
        assert_eq!(self.script.violations.load(Ordering::Relaxed), 0)
    }
}
pub fn shared() -> &'static Mock {
    static SERVER: OnceLock<Mock> = OnceLock::new();
    SERVER.get_or_init(Mock::new)
}
pub fn open(path: &Path) -> Store {
    let mut store = Store::open(path).unwrap();
    store.configure(Some(shared().engine()), &[]).unwrap();
    store
}
async fn handler(
    State(s): State<Arc<Script>>,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> (StatusCode, Json<Value>) {
    s.calls.lock().unwrap().push((uri.path().into(), v.clone()));
    let mode = s.mode.lock().unwrap().clone();
    let reject = || {
        s.violations.fetch_add(1, Ordering::Relaxed);
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"bad request"})),
        )
    };
    if h.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer swarmboard-test-only") {
        return reject();
    }
    if uri.path() == "/api/v1/embeddings" {
        let Some(texts) = v["input"].as_array() else {
            return reject();
        };
        let qwen = v["model"] == "qwen/qwen3-embedding-8b";
        if qwen {
            if v["provider"] != json!({"zdr":true,"max_price":{"prompt":"0.01"}}) {
                return reject();
            }
        } else if v.get("provider").is_some() {
            return reject();
        }
        if v.as_object().unwrap().len() != if qwen { 4 } else { 3 }
            || texts.is_empty()
            || texts.len() > 16
            || v["encoding_format"] != "float"
            || !(qwen || v["model"] == "openai/text-embedding-3-small" || v["model"] == "test/new")
            || texts
                .iter()
                .any(|t| !t.is_string() || t.as_str().unwrap().len() > 4096)
        {
            return reject();
        }
        let mut data = vec![];
        for (i, t) in texts.iter().enumerate() {
            let mut vec = vec![
                0f32;
                if qwen && mode != "short_qwen" {
                    4096
                } else {
                    1536
                }
            ];
            let text = t.as_str().unwrap();
            let index = if text.contains("automobile") || text.contains("vehicle") {
                0
            } else if text.contains("panel") {
                1
            } else {
                2
            };
            vec[index] = 1.;
            data.push(json!({"index":i,"object":"embedding","embedding":vec}));
        }
        data.reverse();
        let name = if let Some(alias) = mode.strip_prefix("alias:") {
            alias
        } else if mode == "wrong_embed" {
            "unrelated/model"
        } else if qwen {
            "Qwen/Qwen3-Embedding-8B"
        } else if v["model"] == "openai/text-embedding-3-small" {
            "text-embedding-3-small"
        } else {
            "test/new"
        };
        return (
            StatusCode::OK,
            Json(json!({"model":name,"object":"list","data":data,"usage":{"total_tokens":8}})),
        );
    }
    let Some(q) = v["questions"].as_object() else {
        return reject();
    };
    let expected_provider = if s.expect_safety_retention.load(Ordering::Relaxed) {
        json!({"only":["openai"],"data_collection":"deny"})
    } else {
        json!({"zdr":true})
    };
    if v.as_object().unwrap().len() != 4
        || v["provider"] != expected_provider
        || q.is_empty()
        || q.len() > BATCH
        || v["model"] != "openai/gpt-6-luna-decisions"
        || v["state"].as_object().map(|m| m.len()) != Some(q.len())
    {
        return reject();
    }
    let mut answers = json!({});
    for (name, question) in q {
        let pair = &v["state"][name];
        if question["type"] != "noul"
            || !question["instructions"]
                .as_str()
                .unwrap_or("")
                .contains(name)
            || !pair["post"].is_string()
            || !pair["context"].is_object()
            || !pair["evidence"].is_object()
        {
            return reject();
        }
        let body = pair["post"].as_str().unwrap();
        let c = &pair["context"];
        let score = if c["goal"] == "muted" || c["task"] == "muted" {
            0.01
        } else if pair["evidence"]["dependency_distance"].is_number() {
            0.96
        } else if body.contains("vehicle") && pair["evidence"]["semantic_cosine"] == 1.0 {
            0.94
        } else if body.contains("payments fraud") && c["role"] == "payments fraud" {
            0.99
        } else if c["task"] == "paint"
            || c["goal"] == "automobile"
            || body.contains("vehicle")
            || body.contains("seal")
        {
            0.02
        } else {
            0.78
        };
        answers[name] = json!({"type":"noul","noul":score});
        match mode.as_str() {
            "malformed" => answers[name] = json!({"type":"choice","choice":"yes"}),
            "refused" => answers[name] = json!({"type":"refusal"}),
            "bad_probability" => answers[name] = json!({"type":"noul","noul":1.1}),
            _ => {}
        }
    }
    let barrier = s.barrier.lock().unwrap().take();
    if let Some(b) = barrier {
        b.wait();
        b.wait();
    }
    if s.fail
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_sub(1))
        .is_ok()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"do not log this provider body"})),
        );
    }
    if mode == "partial" {
        answers = json!({});
    }
    if mode == "data_policy" || mode == "ordinary_404" {
        let message = if mode == "data_policy" {
            "No endpoints found matching your data policy. private-sentinel"
        } else {
            "Unknown endpoint private-sentinel"
        };
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":{"code":404,"message":message}})),
        );
    }
    let model = mode
        .strip_prefix("decision_alias:")
        .unwrap_or("openai/gpt-6-luna-decisions-20261006");
    (
        StatusCode::OK,
        Json(
            json!({"model":model,"answers":answers,"usage":{"input_tokens":23,"output_tokens":0}}),
        ),
    )
}
