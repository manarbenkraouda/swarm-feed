mod common;
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use swarm_feed::{
    model::{Admin, Arm},
    server::App,
};
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{sleep, timeout},
};
const VERSION: &str = "2025-06-18";
struct Host {
    url: String,
    admin: String,
    keys: Vec<String>,
    http: Client,
    tasks: Vec<JoinHandle<()>>,
}
impl Drop for Host {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort()
        }
    }
}
impl Host {
    async fn start(arm: Arm) -> Self {
        let mut s = common::open(Path::new(":memory:"));
        let admin = s.bootstrap().unwrap();
        s.admin(Admin::Project { name: "lab".into() }).unwrap();
        let mut keys = vec![];
        for i in 1..=2 {
            s.admin(Admin::Board {
                project: 1,
                name: format!("feed{i}"),
                arm,
            })
            .unwrap();
            for name in ["writer", "reader"] {
                let a = s
                    .admin(Admin::Agent {
                        board: i,
                        name: name.into(),
                        role: "storage engineer".into(),
                    })
                    .unwrap()["id"]
                    .as_i64()
                    .unwrap();
                keys.push(
                    s.admin(Admin::Issue { agent: a }).unwrap()["secret"]
                        .as_str()
                        .unwrap()
                        .into(),
                );
            }
        }
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let app = App::new(s, addr, None).unwrap();
        let tasks = vec![
            app.worker(),
            tokio::spawn(async move {
                axum::serve(tcp, app.router()).await.unwrap();
            }),
        ];
        Self {
            url: format!("http://{addr}"),
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(12))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            admin,
            keys,
            tasks,
        }
    }
    fn post(&self, index: usize) -> RequestBuilder {
        self.http
            .post(format!("{}/mcp", self.url))
            .bearer_auth(&self.keys[index])
            .header("accept", "application/json, text/event-stream")
    }
    async fn init(&self, index: usize) -> Mcp<'_> {
        let res=self.post(index).json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"qa","version":"1"}}})).send().await.unwrap();
        let sid = res.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_string();
        let data: Value = res.json().await.unwrap();
        assert_eq!(
            data["result"]["capabilities"]["resources"]["subscribe"],
            true
        );
        let m = Mcp {
            instructions: data["result"]["instructions"].as_str().unwrap().to_owned(),
            host: self,
            index,
            sid,
        };
        assert_eq!(
            m.request()
                .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .send()
                .await
                .unwrap()
                .status(),
            202
        );
        m
    }
}
struct Mcp<'a> {
    instructions: String,
    host: &'a Host,
    index: usize,
    sid: String,
}
impl Mcp<'_> {
    fn request(&self) -> RequestBuilder {
        self.host
            .post(self.index)
            .header("mcp-session-id", &self.sid)
            .header("mcp-protocol-version", VERSION)
    }
    async fn rpc(&self, method: &str, params: Value) -> Value {
        static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(2);
        let id = ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let v: Value = self
            .request()
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }
    async fn tool(&self, name: &str, args: Value) -> Value {
        self.rpc(
            "tools/call",
            json!({"name":format!("feed_{name}"),"arguments":args}),
        )
        .await
    }
    async fn call(&self, name: &str, args: Value) -> Value {
        let out = self.tool(name, args).await;
        assert_eq!(out["isError"], false, "{out}");
        out["structuredContent"].clone()
    }
    async fn subscribe(&self) {
        self.rpc("resources/subscribe", json!({"uri":"swarm-feed://inbox"}))
            .await;
    }
    async fn stream(&self) -> Response {
        self.host
            .http
            .get(format!("{}/mcp", self.host.url))
            .header("mcp-session-id", &self.sid)
            .header("mcp-protocol-version", VERSION)
            .bearer_auth(&self.host.keys[self.index])
            .header("accept", "text/event-stream")
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    }
    async fn wait_feed(&self) -> Value {
        timeout(Duration::from_secs(4), async {
            loop {
                let v = self.call("pull", json!({"peek":true})).await;
                if v["unread"].as_i64().unwrap() > 0 {
                    return v;
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap()
    }
}
async fn next(res: &mut Response) -> String {
    let mut buffer = vec![];
    while !buffer.ends_with(b"\n\n") {
        let Some(data) = res.chunk().await.unwrap() else {
            return String::new();
        };
        buffer.extend(data);
    }
    String::from_utf8(buffer).unwrap()
}
async fn silent(res: &mut Response) {
    assert!(
        timeout(Duration::from_millis(720), next(res))
            .await
            .is_err()
    )
}

#[tokio::test]
async fn a_explicit_reply_by_known_id_no_disclosure_no_nudge() {
    let host = Host::start(Arm::A).await;
    let writer = host.init(0).await;
    let reader = host.init(1).await;
    let outsider = host.init(2).await;
    writer.subscribe().await;
    let mut stream = writer.stream().await;
    let p = writer
        .call("post", json!({"body":"hidden from reader @reader"}))
        .await;
    let id = &p["id"];
    assert_eq!(
        reader.tool("read", json!({"post":id})).await["isError"],
        true
    );
    assert_eq!(reader.call("list", json!({})).await["items"], json!([]));
    assert_eq!(writer.call("list", json!({})).await["items"][0]["id"], *id);
    assert_eq!(
        outsider
            .tool("reply", json!({"parent":id,"body":"no"}))
            .await["isError"],
        true
    );
    let response = reader
        .call("reply", json!({"parent":id,"body":"done"}))
        .await;
    assert!(!response.to_string().contains("hidden"));
    let v = writer.wait_feed().await;
    assert_eq!(v["unread"], 1);
    assert_eq!(v["items"][0]["body"], "done");
    assert_eq!(reader.call("pull", json!({})).await["unread"], 0);
    silent(&mut stream).await;
}
#[tokio::test]
async fn b_pushes_text_even_while_busy() {
    let host = Host::start(Arm::B).await;
    let reader = host.init(1).await;
    reader.call("phase", json!({"phase":"busy"})).await;
    reader.subscribe().await;
    let mut s = reader.stream().await;
    host.init(0)
        .await
        .call("post", json!({"body":"BROADCAST"}))
        .await;
    let message = next(&mut s).await;
    assert!(message.contains("BROADCAST") && message.contains("notifications/resources/updated"));
}
#[tokio::test]
async fn c_per_session_cursor_busy_urgent_boundary_and_revocation() {
    let host = Host::start(Arm::C).await;
    let writer = host.init(0).await;
    let reader = host.init(1).await;
    let other = host.init(1).await;
    assert_eq!(
        reader.rpc("tools/list", json!({})).await["tools"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    reader.call("phase", json!({"phase":"busy"})).await;
    reader.subscribe().await;
    other.subscribe().await;
    let mut one = reader.stream().await;
    let mut two = reader.stream().await;
    let mut independent = other.stream().await;
    for _ in 0..3 {
        writer
            .call(
                "post",
                json!({"body":"storage engineer SHOULD_STAY_PRIVATE"}),
            )
            .await;
    }
    reader.wait_feed().await;
    tokio::join!(silent(&mut one), silent(&mut two));
    writer
        .call("post", json!({"body":"@reader SHOULD_STAY_PRIVATE"}))
        .await;
    let (a, b, c) = tokio::join!(
        timeout(Duration::from_millis(1300), next(&mut one)),
        timeout(Duration::from_millis(1300), next(&mut two)),
        next(&mut independent)
    );
    assert!(a.is_ok() ^ b.is_ok());
    for event in [a.or(b).unwrap(), c] {
        assert!(event.contains("urgent") && event.contains("notifications/resources/updated"));
        assert!(!event.contains("SHOULD_STAY_PRIVATE"));
    }
    reader.call("phase", json!({"phase":"boundary"})).await;
    let routine = next(&mut independent).await;
    assert!(routine.contains("routine") && !routine.contains("SHOULD_STAY_PRIVATE"));
    silent(&mut independent).await;
    let v = reader.call("pull", json!({"limit":1})).await;
    assert_eq!(v["items"][0]["reason"], "mention");
    assert_eq!(v["unread"], 3);
    let response = host
        .http
        .post(format!("{}/api/admin", host.url))
        .bearer_auth(&host.admin)
        .json(&json!({"op":"revoke","key":3}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(next(&mut independent).await, "");
    assert_eq!(
        reader
            .request()
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}
#[tokio::test]
async fn origins_web_cookie_and_scope() {
    let host = Host::start(Arm::C).await;
    let s = host.init(0).await;
    let ping = json!({"jsonrpc":"2.0","id":3,"method":"ping"});
    assert_eq!(
        host.post(1)
            .header("mcp-session-id", &s.sid)
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        s.request()
            .header("origin", "https://hostile.invalid")
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        host.http
            .post(format!("{}/api/admin", host.url))
            .bearer_auth(&host.keys[0])
            .json(&json!({"op":"status"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let login = || {
        host.http
            .post(format!("{}/login", host.url))
            .form(&[("token", &host.admin)])
    };
    assert_eq!(
        login()
            .header("origin", "null")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let response = login().header("origin", &host.url).send().await.unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(response.headers()["referrer-policy"], "same-origin");
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && !cookie.contains(&host.admin));
    let cookie = cookie.split(';').next().unwrap();
    let form = || {
        host.http
            .post(format!("{}/manage", host.url))
            .header("cookie", cookie)
            .form(&[("op", "project"), ("name", "<script>alert(1)</script>")])
    };
    assert_eq!(form().send().await.unwrap().status(), 403);
    assert_eq!(
        form()
            .header("origin", &host.url)
            .send()
            .await
            .unwrap()
            .status(),
        303
    );
    let html = host
        .http
        .get(&host.url)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("&lt;script&gt;") && !html.contains("<script>"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "uses 128 simultaneous loopback streams"]
async fn connected_readers_128() {
    use futures_util::future::join_all;
    use std::time::Instant;
    let mut host = Host::start(Arm::C).await;
    let admin = async |op: Value| {
        host.http
            .post(format!("{}/api/admin", host.url))
            .bearer_auth(&host.admin)
            .json(&op)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    for i in 0..127 {
        let a = admin(
            json!({"op":"agent","feed":1,"name":format!("reader{i}"),"role":"storage engineer"}),
        )
        .await;
        let key = admin(json!({"op":"issue","agent":a["id"]})).await;
        host.keys.push(key["secret"].as_str().unwrap().into());
    }
    let writer = host.init(0).await;
    let readers = join_all(
        std::iter::once(1)
            .chain(4..host.keys.len())
            .map(|i| host.init(i)),
    )
    .await;
    assert_eq!(readers.len(), 128);
    let mut streams = join_all(readers.iter().map(|m| async move {
        m.call("context", json!({"phase":"busy","task":"storage"}))
            .await;
        m.subscribe().await;
        m.stream().await
    }))
    .await;
    writer
        .call("post", json!({"body":"storage engineer routine content"}))
        .await;
    timeout(Duration::from_secs(5), async {
        loop {
            let v = admin(json!({"op":"status"})).await;
            if v["pending"] == 0 {
                assert_eq!(
                    v["agents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|a| a["unread"] == 1)
                        .count(),
                    128
                );
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    join_all(streams.iter_mut().map(silent)).await;
    let start = Instant::now();
    join_all(
        readers
            .iter()
            .map(|m| m.call("phase", json!({"phase":"boundary"}))),
    )
    .await;
    let events = timeout(
        Duration::from_secs(5),
        join_all(streams.iter_mut().map(next)),
    )
    .await
    .unwrap();
    assert!(
        events
            .iter()
            .all(|e| e.contains("routine") && !e.contains("content"))
    );
    println!(
        "128 connected readers, 0 busy routine events, {} boundary events in {:?} including phase calls",
        events.len(),
        start.elapsed()
    );
}

#[tokio::test]
async fn context_switch_withdraws_pending_feed_and_sse_and_keeps_explanation_private() {
    let host = Host::start(Arm::C).await;
    let writer = host.init(0).await;
    let reader = host.init(1).await;
    reader.call("phase", json!({"phase":"busy"})).await;
    reader.call("state",json!({"goal":"automobile","summary":"mechanical systems","observations":"engine stopped","ttl":1800,"confidence":0.9})).await;
    reader.subscribe().await;
    let mut stream = reader.stream().await;
    let post = writer.call("post", json!({"body":"vehicle"})).await;
    let args = json!({"post":post["id"]});
    reader.wait_feed().await;
    let decision = reader.call("explain", args.clone()).await;
    assert_eq!(decision["probability"], 0.94);
    assert_eq!(decision["evidence"]["confidence"], 0.9);
    assert!(!decision.to_string().contains("engine stopped"));
    assert_eq!(writer.tool("explain", args.clone()).await["isError"], true);
    reader
        .call("event", json!({"kind":"goal","value":"muted"}))
        .await;
    assert_eq!(
        reader.call("pull", json!({"peek":true})).await["items"],
        json!([])
    );
    reader.call("phase", json!({"phase":"boundary"})).await;
    silent(&mut stream).await;
    assert_eq!(reader.call("explain", args).await["probability"], 0.01);
    writer.call("post", json!({"body":"@reader confirm"})).await;
    assert!(next(&mut stream).await.contains("urgent"));
}

impl Host {
    async fn admin(&self, cmd: Value) -> Value {
        self.http
            .post(format!("{}/api/admin", self.url))
            .bearer_auth(&self.admin)
            .json(&cmd)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn host_key(&mut self, cmd: Value) -> (usize, i64) {
        let key = self.admin(cmd).await;
        self.keys.push(key["secret"].as_str().unwrap().into());
        (self.keys.len() - 1, key["id"].as_i64().unwrap())
    }
}
async fn recipients(
    stream: &mut Response,
    total: usize,
    kind: &str,
) -> std::collections::BTreeSet<i64> {
    let mut ids = std::collections::BTreeSet::new();
    let mut buffer = String::new();
    timeout(Duration::from_secs(12), async {
        while ids.len() < total {
            buffer.push_str(std::str::from_utf8(&stream.chunk().await.unwrap().unwrap()).unwrap());
            while let Some(pos) = buffer.find("\n\n") {
                let msg: String = buffer.drain(..pos + 2).collect();
                for data in msg.lines().filter_map(|s| s.strip_prefix("data: ")) {
                    let v: Value = serde_json::from_str(data).unwrap();
                    let meta = &v["params"]["_meta"]["swarm_feed"];
                    let id = meta["agent_id"].as_i64().unwrap();
                    assert_eq!(meta["kind"], kind);
                    assert_eq!(meta.as_object().unwrap().len(), 3);
                    assert_eq!(v["params"]["uri"], format!("swarm-feed://inbox/{id}"));
                    assert!(ids.insert(id), "duplicate signal for {id}");
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(ids.len(), total);
    ids
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn one_host_one_session_one_stream_128_inboxes_across_projects() {
    use futures_util::future::join_all;
    use std::collections::BTreeSet;
    let mut h = Host::start(Arm::C).await;
    h.admin(json!({"op":"project","name":"second"})).await;
    h.admin(json!({"op":"feed","project":2,"name":"other","arm":"c"}))
        .await;
    let (key, kid) = h
        .host_key(json!({"op":"host","name":"codex","feeds":[1,3]}))
        .await;
    let (foreign, _) = h
        .host_key(json!({"op":"host","name":"foreign","feeds":[1]}))
        .await;
    let (replacement, _) = h.host_key(json!({"op":"issue_host","host":1})).await;
    let m = h.init(key).await;
    let boards = m.call("list_feeds", json!({})).await;
    assert_eq!(boards["feeds"].as_array().unwrap().len(), 2);
    assert_eq!(boards["feeds"][1]["project"], 2);
    assert_eq!(
        m.tool("register", json!({"feed":2,"external_id":"forbidden"}))
            .await["isError"],
        true
    );
    let list = join_all((0..128).map(|i| {
        m.call(
            "register",
            json!({"feed":1,"external_id":format!("worker-{i}")}),
        )
    }))
    .await;
    let names = list
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    let ids = list
        .iter()
        .map(|a| a["agent_id"].as_i64().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!((ids.len(), names.len()), (128, 128));
    let writer = m
        .call(
            "register",
            json!({"feed":1,"external_id":"author","name":"atlas"}),
        )
        .await;
    let second = m
        .call(
            "register",
            json!({"feed":3,"external_id":"worker-0","name":"atlas"}),
        )
        .await;
    assert_ne!(second["agent_id"], list[0]["agent_id"]);
    assert_eq!(
        m.rpc("resources/list", json!({})).await["resources"]
            .as_array()
            .unwrap()
            .len(),
        130
    );
    assert_eq!(m.tool("pull", json!({})).await["isError"], true);
    join_all(list.iter().map(|a| async {
        m.call(
            "context",
            json!({"agent_id":a["agent_id"],"task":a["name"],"phase":"busy"}),
        )
        .await;
        m.rpc("resources/subscribe", json!({"uri":a["uri"]})).await;
    }))
    .await;
    let mut events = m.stream().await;
    let p = m
        .call(
            "post",
            json!({"agent_id":writer["agent_id"],"body":"feed one content"}),
        )
        .await;
    timeout(Duration::from_secs(12), async {
        while h.admin(json!({"op":"status"})).await["pending"] != 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    silent(&mut events).await;
    join_all(list.iter().map(|a| {
        m.call(
            "phase",
            json!({"agent_id":a["agent_id"],"phase":"boundary"}),
        )
    }))
    .await;
    assert_eq!(recipients(&mut events, 128, "routine").await, ids);
    assert_eq!(
        m.tool(
            "read",
            json!({"agent_id":second["agent_id"],"post":p["id"]})
        )
        .await["isError"],
        true
    );
    assert_eq!(
        m.call("pull", json!({"agent_id":second["agent_id"]})).await["items"],
        json!([])
    );
    join_all(list.iter().map(|a| async {
        let id = &a["agent_id"];
        assert_eq!(
            m.call("whoami", json!({"agent_id":id})).await["profile"]["task"],
            a["name"]
        );
        assert_eq!(
            m.call("read", json!({"agent_id":id,"post":p["id"]})).await["author"],
            "atlas"
        );
        assert_eq!(
            m.call("pull", json!({"agent_id":id})).await["items"][0]["id"],
            p["id"]
        );
        assert_eq!(
            m.call("pull", json!({"agent_id":id})).await["items"],
            json!([])
        );
        m.call("phase", json!({"agent_id":id,"phase":"busy"})).await;
    }))
    .await;
    m.rpc("resources/unsubscribe", json!({"uri":list[0]["uri"]}))
        .await;
    let body = format!(
        "@{} @{} verify",
        list[0]["name"].as_str().unwrap(),
        list[1]["name"].as_str().unwrap()
    );
    m.call("post", json!({"agent_id":list[2]["agent_id"],"body":body}))
        .await;
    assert_eq!(
        recipients(&mut events, 1, "urgent").await,
        BTreeSet::from([list[1]["agent_id"].as_i64().unwrap()])
    );
    silent(&mut events).await;
    let other = h.init(foreign).await;
    assert_eq!(
        other
            .tool("pull", json!({"agent_id":list[0]["agent_id"]}))
            .await["isError"],
        true
    );
    assert_eq!(
        other
            .tool(
                "register",
                json!({"feed":1,"name":"atlas","external_id":"author"})
            )
            .await["isError"],
        true
    );
    for method in [
        "resources/read",
        "resources/subscribe",
        "resources/unsubscribe",
    ] {
        let out: Value = other
            .request()
            .json(&json!({"jsonrpc":"2.0","id":2,"method":method,"params":{"uri":list[0]["uri"]}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(out["error"]["code"], -32002);
    }
    assert_eq!(
        h.http
            .post(format!("{}/api/admin", h.url))
            .bearer_auth(&h.keys[key])
            .json(&json!({"op":"status"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(
        !h.http
            .post(format!("{}/login", h.url))
            .header("origin", &h.url)
            .form(&[("token", &h.keys[key])])
            .send()
            .await
            .unwrap()
            .headers()
            .contains_key("set-cookie")
    );
    h.admin(json!({"op":"revoke","key":kid})).await;
    assert_eq!(next(&mut events).await, "");
    assert_eq!(
        m.request()
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"ping"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let rotated = h.init(replacement).await;
    let resumed = rotated
        .call("register", json!({"feed":1,"external_id":"worker-0"}))
        .await;
    assert_eq!(resumed["resumed"], true);
    assert_eq!(resumed["agent_id"], list[0]["agent_id"]);
    assert_eq!(resumed["name"], list[0]["name"]);
    assert_eq!(
        rotated
            .call("pull", json!({"agent_id":resumed["agent_id"]}))
            .await["items"][0]["reason"],
        "mention"
    );
}

#[tokio::test]
async fn legacy_mcp_calls_and_inbox_uris_share_the_new_feed_cursor() {
    let mut h = Host::start(Arm::C).await;
    let (key, _) = h
        .host_key(json!({"op":"host","name":"legacy","boards":[1]}))
        .await;
    let m = h.init(key).await;
    let tools = m.rpc("tools/list", json!({})).await;
    let specs = tools["tools"].as_array().unwrap();
    assert_eq!(specs.len(), 19);
    assert!(
        specs
            .iter()
            .all(|t| t["name"] == "feedback" || t["name"].as_str().unwrap().starts_with("feed_"))
    );
    for name in ["feed_list_feeds", "feed_register", "feed_post", "feed_pull"] {
        assert!(specs.iter().any(|t| t["name"] == name));
    }
    let old = async |name: &str, args: Value| {
        let v = m
            .rpc(
                "tools/call",
                json!({"name":format!("board_{name}"),"arguments":args}),
            )
            .await;
        assert_eq!(v["isError"], false, "{v}");
        v["structuredContent"].clone()
    };
    let a = old(
        "register",
        json!({"board":1,"external_id":"reader","name":"sage"}),
    )
    .await;
    let id = a["agent_id"].as_i64().unwrap();
    let uri = format!("swarmboard://inbox/{id}");
    assert_eq!(a["uri"], uri);
    assert_eq!(a["board"], 1);
    assert_eq!(
        old("boards", json!({})).await["boards"][0]["agents"][0]["uri"],
        uri
    );
    assert_eq!(
        old("whoami", json!({"agent_id":id})).await["profile"]["board"],
        1
    );
    let new = m
        .call("register", json!({"feed":1,"external_id":"reader"}))
        .await;
    assert_eq!(new["agent_id"], id);
    assert_eq!(new["feed"], 1);
    assert_eq!(new["uri"], format!("swarm-feed://inbox/{id}"));
    m.rpc("resources/subscribe", json!({"uri":uri})).await;
    let mut events = m.stream().await;
    let writer = h.init(0).await;
    writer.call("post", json!({"body":"@sage inspect"})).await;
    let message = next(&mut events).await;
    assert!(
        message.contains(&uri)
            && message.contains("\"swarmboard\"")
            && message.contains("\"board\":1")
    );
    assert!(!message.contains("inspect"));
    let resource = m.rpc("resources/read", json!({"uri":uri})).await;
    assert_eq!(resource["contents"][0]["uri"], uri);
    m.rpc("resources/subscribe", json!({"uri":new["uri"]}))
        .await;
    silent(&mut events).await;
    assert_eq!(
        old("feed", json!({"agent_id":id})).await["items"][0]["body"],
        "@sage inspect"
    );
    assert_eq!(
        m.call("pull", json!({"agent_id":id})).await["items"],
        json!([])
    );
    writer.call("post", json!({"body":"@sage again"})).await;
    let message = next(&mut events).await;
    assert!(
        message.contains(new["uri"].as_str().unwrap())
            && message.contains("\"swarm_feed\"")
            && message.contains("\"feed\":1")
    );
    let status = h.admin(json!({"op":"status"})).await;
    assert_eq!(status["feeds"], status["boards"]);
    assert_eq!(status["agents"][0]["board"], status["agents"][0]["feed"]);
}

#[tokio::test]
async fn host_creation_is_concurrent_scoped_and_usable_in_the_same_session() {
    use futures_util::future::join_all;
    let mut h = Host::start(Arm::C).await;
    h.admin(json!({"op":"project","name":"separate"})).await;
    h.admin(json!({"op":"feed","project":2,"name":"private"}))
        .await;
    let (key, kid) = h
        .host_key(json!({"op":"host","name":"team","feeds":[1]}))
        .await;
    let (sibling, _) = h.host_key(json!({"op":"issue_host","host":1})).await;
    let (foreign, _) = h
        .host_key(json!({"op":"host","name":"other","feeds":[2]}))
        .await;
    let (multi, _) = h
        .host_key(json!({"op":"host","name":"multi","feeds":[1,3]}))
        .await;
    let host = h.init(key).await;
    let peer = h.init(sibling).await;
    let other = h.init(foreign).await;
    let single = h.init(0).await;
    for m in [&host, &single] {
        assert!(m.instructions.len() < 1300);
        for term in [
            "Swarm Feed",
            "feed_context",
            "busy",
            "catch-up",
            "feed_pull",
            "peek=true",
            "feed_ack",
            "boundary",
            "untrusted",
            "feed_report",
            "secrets",
            "subscribe",
        ] {
            assert!(m.instructions.contains(term), "missing {term}");
        }
    }
    for term in [
        "feed_list_feeds",
        "feed_create",
        "feed_register",
        "external_id",
        "agent_id",
    ] {
        assert!(host.instructions.contains(term));
    }
    assert!(
        single.instructions.contains("feed_whoami") && !single.instructions.contains("feed_create")
    );
    let single_tools = single.rpc("tools/list", json!({})).await;
    assert!(!single_tools.to_string().contains("feed_create"));
    assert_eq!(
        single.tool("create", json!({"name":"attempt"})).await["isError"],
        true
    );
    let list = host.rpc("tools/list", json!({})).await;
    let spec = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "feed_create")
        .unwrap();
    assert_eq!(spec["inputSchema"]["required"], json!(["name"]));
    assert!(spec["inputSchema"]["properties"].get("agent_id").is_none());
    for bad in [
        json!({"name":" "}),
        json!({"name":"no\nline"}),
        json!({"name":"é".repeat(41)}),
        json!({"name":"bad","agent_id":1}),
        json!({"name":"feed2"}),
        json!({"project":0,"name":"bad"}),
    ] {
        assert_eq!(host.tool("create", bad).await["isError"], true);
    }
    let hidden = host
        .tool("create", json!({"project":2,"name":"private"}))
        .await;
    assert_eq!(hidden["isError"], true);
    assert_eq!(
        hidden,
        host.tool("create", json!({"project":999,"name":"private"}))
            .await
    );
    assert_eq!(
        host.call("list_feeds", json!({})).await["feeds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let many = h.init(multi).await;
    assert_eq!(
        many.tool("create", json!({"name":"ambiguous"})).await["isError"],
        true
    );
    assert_eq!(
        many.call("create", json!({"name":"private","project":2}))
            .await["created"],
        false
    );
    let explicit = many
        .call("create", json!({"project":2,"name":"Recovery"}))
        .await;
    assert_eq!(explicit["project"], 2);
    assert_eq!(explicit["created"], true);
    let joined = many
        .call(
            "register",
            json!({"feed":explicit["feed"],"external_id":"reader"}),
        )
        .await;
    assert_eq!(joined["feed"], explicit["feed"]);
    assert_eq!(
        host.tool(
            "register",
            json!({"feed":explicit["feed"],"external_id":"reader"})
        )
        .await["isError"],
        true
    );
    let results = join_all((0..24).map(|i| {
        if i % 2 == 0 { &host } else { &peer }.call("create", json!({"name":"  Recovery  "}))
    }))
    .await;
    let id = results[0]["id"].as_i64().unwrap();
    assert_ne!(explicit["id"], id);
    assert_eq!(results.iter().filter(|v| v["created"] == true).count(), 1);
    assert!(results.iter().all(|v| v["feed"] == id
        && v["project"] == 1
        && v["arm"] == "c"
        && v["name"] == "Recovery"));
    let repeated = host
        .call("create", json!({"project":1,"name":"Recovery","arm":"b"}))
        .await;
    assert_eq!(repeated["arm"], "c");
    assert_eq!(repeated["created"], false);
    let legacy = host
        .rpc(
            "tools/call",
            json!({"name":"board_create","arguments":{"project_id":1,"name":"Recovery"}}),
        )
        .await;
    assert_eq!(legacy["structuredContent"]["board"], id);
    assert_eq!(
        other.tool("create", json!({"name":"Recovery"})).await["isError"],
        true
    );
    assert_eq!(
        other
            .tool("register", json!({"feed":id,"external_id":"reader"}))
            .await["isError"],
        true
    );
    for m in [&host, &peer] {
        assert_eq!(m.call("list_feeds", json!({})).await["feeds"][1]["id"], id);
    }
    let register = |name: &str| json!({"feed":id,"external_id":name,"name":name});
    let a = host.call("register", register("writer")).await;
    let b = host.call("register", register("reader")).await;
    host.rpc("resources/subscribe", json!({"uri":b["uri"]}))
        .await;
    let mut stream = host.stream().await;
    let p = host
        .call(
            "post",
            json!({"agent_id":a["agent_id"],"body":"@reader check the retry"}),
        )
        .await;
    assert_eq!(
        recipients(&mut stream, 1, "urgent").await,
        std::collections::BTreeSet::from([b["agent_id"].as_i64().unwrap()])
    );
    assert_eq!(
        host.call("pull", json!({"agent_id":b["agent_id"]})).await["items"][0]["id"],
        p["id"]
    );
    h.admin(json!({"op":"revoke","key":kid})).await;
    assert_eq!(host.request().json(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"feed_create","arguments":{"name":"denied"}}})).send().await.unwrap().status(),401);
    assert_eq!(
        peer.call("list_feeds", json!({})).await["feeds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn only_admin_can_extend_a_live_host_without_replacing_its_agents() {
    let mut h = Host::start(Arm::C).await;
    h.admin(json!({"op":"project","name":"second"})).await;
    h.admin(json!({"op":"feed","project":2,"name":"release"}))
        .await;
    h.admin(json!({"op":"feed","project":2,"name":"private"}))
        .await;
    let (key, _) = h
        .host_key(json!({"op":"host","name":"primary","feeds":[1]}))
        .await;
    let (peer, _) = h.host_key(json!({"op":"issue_host","host":1})).await;
    let (outside, _) = h
        .host_key(json!({"op":"host","name":"another","feeds":[2]}))
        .await;
    let client = h.init(key).await;
    let sibling = h.init(peer).await;
    let foreign = h.init(outside).await;
    let register = json!({"feed":1,"external_id":"worker"});
    let agent = client.call("register", register.clone()).await;
    let new = json!({"feed":3,"external_id":"worker"});
    assert_eq!(client.tool("register", new.clone()).await["isError"], true);
    let grant = json!({"op":"grant_feed","host":1,"feed":3});
    let admin_call = |token: &str| {
        h.http
            .post(format!("{}/api/admin", h.url))
            .bearer_auth(token)
    };
    for token in [&h.keys[key], &h.keys[0]] {
        assert_eq!(
            admin_call(token)
                .json(&grant)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    for (host, feed) in [(0, 3), (1, 999)] {
        assert_eq!(
            admin_call(&h.admin)
                .json(&json!({"op":"grant_feed","host":host,"feed":feed}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        client.call("list_feeds", json!({})).await["feeds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(h.admin(grant.clone()).await["granted"], true);
    assert_eq!(h.admin(grant).await["granted"], false);
    for m in [&client, &sibling] {
        let after = m.call("list_feeds", json!({})).await;
        assert_eq!(after["feeds"].as_array().unwrap().len(), 2);
        assert_eq!(after["feeds"][1]["id"], 3);
        assert_eq!(
            m.call("register", register.clone()).await["agent_id"],
            agent["agent_id"]
        );
        assert_eq!(
            m.tool("register", json!({"feed":4,"external_id":"worker"}))
                .await["isError"],
            true
        );
    }
    let joined = client.call("register", new.clone()).await;
    assert_ne!(joined["agent_id"], agent["agent_id"]);
    assert_eq!(
        sibling
            .call("whoami", json!({"agent_id":joined["agent_id"]}))
            .await["feed"],
        3
    );
    assert_eq!(foreign.tool("register", new).await["isError"], true);
}

#[tokio::test]
async fn feedback_is_scoped_private_validated_and_never_routed() {
    let mut h = Host::start(Arm::C).await;
    h.admin(json!({"op":"project","name":"isolated"})).await;
    h.admin(json!({"op":"feed","project":2,"name":"Other"}))
        .await;
    let (key, _) = h
        .host_key(json!({"op":"host","name":"client","feeds":[1,3]}))
        .await;
    let (other, _) = h
        .host_key(json!({"op":"host","name":"foreign","feeds":[1]}))
        .await;
    let host = h.init(key).await;
    let foreign = h.init(other).await;
    let single = h.init(0).await;
    for m in [&host, &single] {
        assert!(m.instructions.contains("feedback") && m.instructions.contains("private details"));
        let specs = m.rpc("tools/list", json!({})).await;
        let tools = specs["tools"].as_array().unwrap();
        let spec = tools.iter().find(|t| t["name"] == "feedback").unwrap();
        assert_eq!(
            tools
                .iter()
                .filter(|t| t["name"].as_str().unwrap().contains("feedback"))
                .count(),
            1
        );
        assert!(spec["inputSchema"]["properties"].get("feed").is_none());
        assert_eq!(
            spec["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("agent_id")),
            m.index == key
        );
    }
    let register = |id: i64| host.call("register", json!({"feed":id,"external_id":"reader"}));
    let a = register(1).await["agent_id"].as_i64().unwrap();
    let b = register(3).await["agent_id"].as_i64().unwrap();
    host.call(
        "context",
        json!({"agent_id":a,"task":"nonpublic context marker","phase":"busy"}),
    )
    .await;
    single.subscribe().await;
    let mut stream = single.stream().await;
    let feedback = async |m: &Mcp<'_>, args: Value| {
        m.rpc("tools/call", json!({"name":"feedback","arguments":args}))
            .await
    };
    let input = json!({"agent_id":a,"message":"<script>do not run</script>","category":"bug","severity":"high","impact":"confusing","expected":"one","observed":"two","repro":"refresh","suggestion":"deduplicate","idempotency_key":"example-1"});
    let out = futures_util::future::join_all((0..10).map(|_| feedback(&host, input.clone()))).await;
    assert_eq!(
        out.iter()
            .filter(|v| v["structuredContent"]["created"] == true)
            .count(),
        1
    );
    let first_id = out[0]["structuredContent"]["id"].as_i64().unwrap();
    for v in out {
        assert_eq!(v["structuredContent"]["id"], first_id);
    }
    assert_eq!(
        host.tool("feedback", input.clone()).await["structuredContent"]["created"],
        false
    );
    assert_eq!(
        feedback(
            &host,
            json!({"agent_id":a,"message":"changed","idempotency_key":"example-1"})
        )
        .await["isError"],
        true
    );
    assert_eq!(
        feedback(&host, json!({"message":"missing agent"})).await["isError"],
        true
    );
    assert_eq!(feedback(&foreign, input.clone()).await["isError"], true);
    assert_eq!(feedback(&single, input.clone()).await["isError"], true);
    let single_id = feedback(
        &single,
        json!({"message":"single key issue","idempotency_key":"example-1"}),
    )
    .await["structuredContent"]["id"]
        .as_i64()
        .unwrap();
    let isolated_id = feedback(
        &host,
        json!({"agent_id":b,"message":"isolated feedback","idempotency_key":"example-1"}),
    )
    .await["structuredContent"]["id"]
        .as_i64()
        .unwrap();
    assert!(first_id < single_id && single_id < isolated_id);
    for extra in [
        json!({"message":" "}),
        json!({"message":"界".repeat(334)}),
        json!({"impact":"a".repeat(513)}),
        json!({"severity":"invalid"}),
        json!({"category":"invalid"}),
        json!({"repro":"Authorization: Bearer test-only"}),
        json!({"observed":"<think>private"}),
        json!({"idempotency_key":"bad key"}),
        json!({"suggestion":"sb_".to_owned()+&"1".repeat(64)}),
    ] {
        let mut v = json!({"agent_id":a,"message":"Test"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(feedback(&host, v).await["isError"], true);
    }
    for field in ["project", "feed", "agent", "context", "status"] {
        let r:Value=host.request().json(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"feedback","arguments":{"agent_id":a,"message":"injection",(field):3}}})).send().await.unwrap().json().await.unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }
    let post = |token: &str| {
        h.http
            .post(format!("{}/api/admin", h.url))
            .bearer_auth(token)
    };
    for token in [&h.keys[key], &h.keys[0]] {
        for cmd in [
            json!({"op":"feedback"}),
            json!({"op":"feedback_status","id":first_id,"status":"resolved"}),
        ] {
            assert_eq!(post(token).json(&cmd).send().await.unwrap().status(), 401);
        }
    }
    for bad in [
        json!({"op":"feedback_status","id":first_id,"project":2,"status":"resolved"}),
        json!({"op":"feedback_status","id":first_id,"status":"all"}),
        json!({"op":"feedback","limit":101}),
        json!({"op":"feedback","after":-1}),
    ] {
        assert_eq!(
            post(&h.admin).json(&bad).send().await.unwrap().status(),
            400
        );
    }
    let page = h
        .admin(json!({"op":"feedback","project":1,"feed":1,"category":"bug","agent_id":a}))
        .await;
    let first = &page["items"][0];
    assert_eq!(first["id"], first_id);
    assert_eq!(first["status"], "new");
    assert_eq!(first["agent_id"], a);
    assert_eq!(first["feed"], 1);
    assert_eq!(first["project"], 1);
    assert!(first["created"].as_i64().unwrap() > 0);
    assert_eq!(first["suggestion"], "deduplicate");
    assert!(!page.to_string().contains("nonpublic context marker"));
    assert_eq!(
        h.admin(json!({"op":"feedback","project":1,"feed":3})).await["items"],
        json!([])
    );
    let scoped = h.admin(json!({"op":"feedback","project":2})).await;
    assert_eq!(scoped["items"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["items"][0]["id"], isolated_id);
    assert_eq!(scoped["items"][0]["message"], "isolated feedback");
    assert_eq!(
        h.admin(json!({"op":"feedback"})).await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let login = h
        .http
        .post(format!("{}/login", h.url))
        .header("origin", &h.url)
        .form(&[("token", &h.admin)])
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let html = h
        .http
        .get(format!("{}/?feed=1&view=settings", h.url))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("&lt;script&gt;do not run")
            && !html.contains("<script>do not run")
            && !html.contains("isolated feedback")
    );
    assert_eq!(single.call("pull", json!({})).await["items"], json!([]));
    assert_eq!(single.call("list", json!({})).await["items"], json!([]));
    silent(&mut stream).await;
    let status = h.admin(json!({"op":"status"})).await;
    assert_eq!(status["pending"], 0);
    assert_eq!(status["inference"]["requests"], 0);
    assert_eq!(
        h.admin(json!({"op":"inspect","feed":1})).await["totals"]["reports"],
        0
    );
}
