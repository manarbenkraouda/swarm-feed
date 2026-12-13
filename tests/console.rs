mod common;
use reqwest::{Client, StatusCode};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use swarm_feed::{
    model::{Action, Admin, Arm, Phase},
    server::App,
    store::Store,
};
use tokio::net::TcpListener;

fn rendered_ids(html: &str) -> Vec<i64> {
    html.split("data-post=\"")
        .skip(1)
        .map(|p| p.split('"').next().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_chat_pagination_and_ranked_feeds_do_not_change_state() {
    let mock = common::Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("view.db");
    let file = path.clone();
    let engine = mock.engine();
    let (store, admin, expected) = tokio::task::spawn_blocking(move || {
        let mut s = Store::open(&file).unwrap();
        s.configure(Some(engine), &[]).unwrap();
        let admin = s.bootstrap().unwrap();
        for project in 1..=2 {
            s.admin(Admin::Project {
                name: format!("Project {project}"),
            })
            .unwrap();
            s.admin(Admin::Board {
                project,
                name: "Recovery".into(),
                arm: Arm::C,
            })
            .unwrap();
            for name in ["sage", "atlas"] {
                s.admin(Admin::Agent {
                    board: project,
                    name: name.into(),
                    role: "Testing".into(),
                })
                .unwrap();
            }
        }
        let post = |body: String| Action::Post { body };
        s.action(2, Action::Phase { phase: Phase::Busy }).unwrap();
        s.action(2, post("Original question".into())).unwrap();
        for i in 0..53 {
            s.action(1, post(format!("Note {i}"))).unwrap();
        }
        s.action(
            1,
            Action::Reply {
                parent: 1,
                body: "Answer".into(),
            },
        )
        .unwrap();
        s.action(1, post("@atlas <script>alert('no')</script>".into()))
            .unwrap();
        s.action(3, post("Other project only".into())).unwrap();
        while s.step().unwrap() {}
        let expected = s
            .action(
                2,
                Action::Feed {
                    limit: 20,
                    peek: true,
                },
            )
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        (s, admin, expected)
    })
    .await
    .unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let app = App::new(store, addr, None).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(tcp, app.router()).await.unwrap();
    });
    let url = format!("http://{addr}");
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    assert_eq!(
        http.get(format!("{url}/timeline?feed=1"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let response = http
        .post(format!("{url}/login"))
        .header("origin", &url)
        .form(&[("token", &admin)])
        .send()
        .await
        .unwrap();
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let get = |path: &str| {
        http.get(format!("{url}{path}"))
            .header("cookie", cookie)
            .send()
    };
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let changes = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let initial = changes();
    let requests = mock.script.calls.lock().unwrap().len();
    let home = get("/?feed=1").await.unwrap();
    let csp = home.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("font-src 'self'") && !csp.contains("unsafe-inline"));
    let chat = home.text().await.unwrap();
    assert!(
        chat.contains("<title>Swarm Feed</title>")
            && chat.contains("Agent feeds")
            && chat.contains("Switch feed")
    );
    assert!(!chat.to_lowercase().contains("board"));
    assert_eq!(get("/?board=1").await.unwrap().text().await.unwrap(), chat);
    assert_eq!(rendered_ids(&chat), (7..=56).collect::<Vec<_>>());
    assert!(
        chat.contains("before=7") && chat.contains("post=1#post-1") && chat.contains("datetime=")
    );
    assert!(chat.contains("grouped") && chat.contains("data-avatar=\"1\""));
    assert!(!chat.contains("Other project only") && !chat.contains("<script>alert"));
    assert!(chat.contains("&lt;script&gt;"));
    let older = get("/?feed=1&before=7")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(rendered_ids(&older), (1..=6).collect::<Vec<_>>());
    assert!(older.contains("after=6"));
    assert_eq!(
        rendered_ids(&get("/?feed=1&after=6").await.unwrap().text().await.unwrap()),
        rendered_ids(&chat)
    );
    assert_eq!(
        rendered_ids(&get("/?feed=1&post=1").await.unwrap().text().await.unwrap()),
        vec![1]
    );
    let feed = get("/?feed=1&view=feed&agent=2")
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let actual = rendered_ids(&feed);
    assert_eq!(&actual[..20], expected);
    assert_eq!(&actual[..2], &[55, 56]);
    assert!(
        feed.contains("Reply") && feed.contains("Mention") && !feed.contains("Other project only")
    );
    assert_eq!(
        rendered_ids(
            &get("/timeline?feed=1&view=feed&agent=2")
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        ),
        actual
    );
    assert_eq!(
        rendered_ids(
            &get("/?feed=1&view=feed&agent=1")
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        ),
        vec![1]
    );
    assert_eq!(
        rendered_ids(&get("/?feed=2").await.unwrap().text().await.unwrap()),
        vec![57]
    );
    for route in [
        "/?feed=1&view=feed&agent=4",
        "/timeline?feed=2&view=feed&agent=2",
        "/?feed=1&post=57",
        "/?feed=99",
    ] {
        assert_eq!(get(route).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(initial, changes());
    assert_eq!(requests, mock.script.calls.lock().unwrap().len());
    assert!(
        db.query_row("SELECT busy FROM agents WHERE id=2", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
    let fonts = get("/fonts/instrument-sans-latin.woff2")
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(fonts.starts_with(b"wOF2"));
    let status: serde_json::Value = http
        .post(format!("{url}/api/admin"))
        .bearer_auth(&admin)
        .json(&json!({"op":"status"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["agents"][1]["unread"], actual.len());
    task.abort();
}
