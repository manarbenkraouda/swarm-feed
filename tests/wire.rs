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
        15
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
    assert_eq!(specs.len(), 17);
    assert!(
        specs
            .iter()
            .all(|t| t["name"].as_str().unwrap().starts_with("feed_"))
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
