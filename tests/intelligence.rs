mod common;
use common::Mock;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
};
use swarmboard::{intelligence::index_step, model::*, provider::*, store::*};
fn board(s: &mut Store, project: i64) -> (i64, i64) {
    let b = s
        .admin(Admin::Board {
            project,
            name: "room".into(),
            arm: Arm::C,
        })
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let mut add = |name: &str| {
        s.admin(Admin::Agent {
            board: b,
            name: name.into(),
            role: "".into(),
        })
        .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    (add("sender"), add("owner"))
}
fn setup(server: &Mock, path: &Path, repos: &[String]) -> Store {
    let mut s = Store::open(path).unwrap();
    s.configure(Some(server.engine()), repos).unwrap();
    s.bootstrap().unwrap();
    s.admin(Admin::Project {
        name: "left".into(),
    })
    .unwrap();
    board(&mut s, 1);
    s
}
fn drain(s: &mut Store) {
    while s.step().unwrap() {}
}
fn send(s: &mut Store, agent: i64, text: &str) -> i64 {
    s.action(agent, Action::Post { body: text.into() }).unwrap()["id"]
        .as_i64()
        .unwrap()
}
fn peek(s: &mut Store, agent: i64) -> Value {
    s.action(
        agent,
        Action::Feed {
            peek: true,
            limit: 8,
        },
    )
    .unwrap()["items"]
        .clone()
}
fn why(s: &mut Store, agent: i64, post: i64) -> Value {
    s.action(agent, Action::Explain { post }).unwrap()
}
fn snapshot(s: &mut Store, a: i64, goal: &str) {
    s.action(
        a,
        Action::State {
            state: Working {
                goal: goal.into(),
                ..Default::default()
            },
        },
    )
    .unwrap();
}
fn refresh(db: &Mutex<Store>) -> Value {
    db.lock()
        .unwrap()
        .admin(Admin::Refresh { project: 1 })
        .unwrap();
    assert!(index_step(db).unwrap());
    db.lock().unwrap().admin(Admin::Status).unwrap()["projects"][0]["index"].clone()
}
#[test]
fn old_schema_retains_keys_posts_jobs_and_read_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../src/schema.sql")).unwrap();
    db.execute_batch(
        "INSERT INTO projects VALUES(1,'old');
    INSERT INTO boards(id,project,name,arm) VALUES(1,1,'main','c');
    INSERT INTO agents(id,board,name,role) VALUES(1,1,'owner','engineer'),(2,1,'other','testing');
    INSERT INTO posts(board,author,body) VALUES(1,2,'already read'),(1,2,'pending');
    INSERT INTO reads VALUES(1,1,1);
    INSERT INTO jobs(board,post,ceiling) VALUES(1,2,2);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO keys(digest,agent) VALUES(?,1)",
        [hash("fixture")],
    )
    .unwrap();
    drop(db);
    let mut s = common::open(&path);
    assert_eq!(s.auth("fixture").unwrap().agent, Some(1));
    assert_eq!(count(&s.db, "PRAGMA user_version", []).unwrap(), 1);
    drain(&mut s);
    assert_eq!(peek(&mut s, 1).as_array().unwrap().len(), 1);
    assert_eq!(peek(&mut s, 1)[0]["body"], "pending");
}
#[test]
fn actual_source_graph_refresh_restart_isolation_and_zero_cost_noop() {
    let mock = Mock::new();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("fixture");
    let root = repo.join("src");
    fs::create_dir_all(&root).unwrap();
    for file in ["cipher.rs", "relay.rs", "panel.rs", "lib.rs"] {
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("fixtures/impact/src")
                .join(file),
            root.join(file),
        )
        .unwrap();
    }
    fs::write(repo.join(".gitignore"), "src/excluded.rs\n").unwrap();
    fs::write(root.join(".gitignore"), "local.rs\n").unwrap();
    for name in ["excluded.rs", "local.rs", "secrets.rs", ".env.rs"] {
        fs::write(root.join(name), "fn forbidden(){}").unwrap();
    }
    fs::write(root.join("keys.rs"), "let token = \"forbidden\";").unwrap();
    fs::write(root.join("binary.rs"), b"\x00forbidden").unwrap();
    std::os::unix::fs::symlink(root.join("cipher.rs"), repo.join("link.rs")).unwrap();
    std::os::unix::fs::symlink(&root, repo.join("alias")).unwrap();
    let path = temp.path().join("data");
    let roots = [format!("1={}", repo.display())];
    let db = Mutex::new(setup(&mock, &path, &roots));
    let first = refresh(&db);
    assert_eq!(first["files"], 4, "{first}");
    assert_eq!(first["encoded"], 4);
    assert!(
        !mock.script.calls.lock().unwrap()[0]
            .1
            .to_string()
            .contains("forbidden")
    );
    let id;
    {
        let mut s = db.lock().unwrap();
        let impact = s
            .admin(Admin::Impact {
                project: 1,
                reference: "seal".into(),
            })
            .unwrap();
        assert_eq!(impact["distance"]["src/panel.rs"], 2);
        assert!(impact["edges"].to_string().contains("calls"));
        assert!(impact["edges"].to_string().contains("imports"));
        s.action(
            2,
            Action::Context {
                task: Some("paint".into()),
                role: None,
                files: None,
                actions: None,
                phase: None,
            },
        )
        .unwrap();
        let post = send(&mut s, 1, "seal");
        drain(&mut s);
        let reason = why(&mut s, 2, post);
        assert_eq!(reason["evidence"]["dependency_distance"], 2);
        assert_eq!(reason["probability"], 0.96);
        assert_eq!(peek(&mut s, 2)[0]["body"], "seal");
        id = count(&s.db, "SELECT id FROM deliveries WHERE agent=2", []).unwrap();
        s.admin(Admin::Project {
            name: "right".into(),
        })
        .unwrap();
        let (writer, reader) = board(&mut s, 2);
        s.action(
            reader,
            Action::Context {
                task: Some("paint".into()),
                role: None,
                files: None,
                actions: None,
                phase: None,
            },
        )
        .unwrap();
        let p2 = send(&mut s, writer, "seal");
        drain(&mut s);
        assert_eq!(peek(&mut s, reader), json!([]));
        assert!(s.action(reader, Action::Explain { post }).is_err());
        assert!(why(&mut s, reader, p2)["evidence"]["dependency_distance"].is_null());
        assert!(s.admin(Admin::Refresh { project: 2 }).is_err());
        assert!(
            s.admin(Admin::Impact {
                project: 2,
                reference: "seal".into()
            })
            .is_err()
        );
        assert!(
            serde_json::from_value::<Admin>(json!({"op":"refresh","project":1,"path":"/"}))
                .is_err()
        );
    }
    drop(db);
    let mut s = Store::open(&path).unwrap();
    s.configure(Some(mock.engine()), &roots).unwrap();
    let db = Mutex::new(s);
    let before = mock.script.calls.lock().unwrap().len();
    let second = refresh(&db);
    assert_eq!(second["reused"], 4);
    assert_eq!(second["removed"], 0);
    {
        let mut s = db.lock().unwrap();
        assert!(
            !s.step().unwrap(),
            "no scoring jobs after unchanged refresh"
        );
        assert_eq!(
            count(&s.db, "SELECT id FROM deliveries WHERE agent=2", []).unwrap(),
            id
        );
        assert_eq!(mock.script.calls.lock().unwrap().len(), before);
        assert_eq!(why(&mut s, 2, 1)["probability"], 0.96);
    }
    fs::remove_file(root.join("relay.rs")).unwrap();
    fs::write(root.join("cipher.rs"), "pub fn changed() {}").unwrap();
    let third = refresh(&db);
    assert_eq!(third["encoded"], 1);
    assert_eq!(third["reused"], 2);
    assert_eq!(third["removed"], 1);
    let mut s = db.into_inner().unwrap();
    drain(&mut s);
    assert_eq!(peek(&mut s, 2), json!([]));
    let v = s
        .admin(Admin::Impact {
            project: 1,
            reference: "seal".into(),
        })
        .unwrap();
    assert_eq!(v["distance"], json!({}));
    s.configure(
        Some(Arc::new(Engine::mock(mock.addr, "test/new", 100).unwrap())),
        &roots,
    )
    .unwrap();
    assert!(
        s.admin(Admin::Impact {
            project: 1,
            reference: "changed".into()
        })
        .is_err()
    );
    let db = Mutex::new(s);
    assert_eq!(refresh(&db)["encoded"], 3);
    mock.verify();
}
#[test]
fn typed_aliases_vector_cache_and_scoped_ttl_events() {
    let mock = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mock.db");
    let mut s = setup(&mock, &file, &[]);
    snapshot(&mut s, 2, "automobile");
    let post = send(&mut s, 1, "vehicle");
    drain(&mut s);
    let detail = why(&mut s, 2, post);
    assert_eq!(detail["probability"], 0.94);
    assert_eq!(detail["evidence"]["semantic_cosine"], 1.0);
    assert_eq!(mock.count("embeddings"), 1);
    assert!(s.action(1, Action::Explain { post }).is_err());
    drop(s);
    let mut s = Store::open(&file).unwrap();
    s.configure(Some(mock.engine()), &[]).unwrap();
    send(&mut s, 1, "vehicle");
    drain(&mut s);
    assert_eq!(mock.count("embeddings"), 1);
    assert_eq!(mock.count("decisions"), 2);
    s.action(
        2,
        Action::Event {
            kind: EventKind::Goal,
            value: "muted".into(),
            ttl: Some(90),
        },
    )
    .unwrap();
    assert_eq!(peek(&mut s, 2), json!([]));
    drain(&mut s);
    assert_eq!(why(&mut s, 2, post)["probability"], 0.01);
    assert_eq!(peek(&mut s, 2), json!([]));
    s.action(
        2,
        Action::Event {
            kind: EventKind::Edit,
            value: "src/panel.rs".into(),
            ttl: None,
        },
    )
    .unwrap();
    assert_eq!(
        s.action(2, Action::Whoami).unwrap()["working"]["state"]["touched"],
        "src/panel.rs"
    );
    assert!(s.action(1, Action::Whoami).unwrap()["working"].is_null());
    assert!(
        s.action(
            2,
            Action::State {
                state: Working {
                    ttl: 0,
                    ..Default::default()
                }
            }
        )
        .is_err()
    );
    s.db.execute("UPDATE working SET expires=unixepoch()-1", [])
        .unwrap();
    drain(&mut s);
    assert!(s.action(2, Action::Whoami).unwrap()["working"].is_null());
    s.action(
        1,
        Action::Edit {
            post,
            body: "changed".into(),
            version: Some(1),
        },
    )
    .unwrap();
    assert!(s.action(2, Action::Explain { post }).is_err());
    drain(&mut s);
    assert_eq!(why(&mut s, 2, post)["version"], 2);
    mock.verify();
}
#[test]
fn errors_are_durable_redacted_and_urgent_bypasses_the_provider() {
    let mock = Mock::new();
    let mut s = setup(&mock, Path::new(":memory:"), &[]);
    mock.script.fail.store(3, Ordering::Relaxed);
    send(&mut s, 1, "routine");
    for i in 0..3 {
        if i > 0 {
            s.db.execute("UPDATE jobs SET retry_after=0", []).unwrap();
        }
        assert!(s.step().is_err());
        assert_eq!(peek(&mut s, 2), json!([]));
    }
    assert!(!s.step().unwrap());
    let status = s.admin(Admin::Status).unwrap();
    assert_eq!(status["inference"]["blocked_jobs"], 1);
    assert!(!status.to_string().contains("provider body"));
    assert_eq!(mock.count("embeddings"), 1);
    let id = send(&mut s, 2, "original");
    send(&mut s, 1, "@owner urgent");
    s.action(
        1,
        Action::Reply {
            parent: id,
            body: "urgent reply".into(),
        },
    )
    .unwrap();
    assert_eq!(peek(&mut s, 2)[0]["reason"], "reply");
    assert_eq!(peek(&mut s, 2)[1]["reason"], "mention");
    s.admin(Admin::Retry).unwrap();
    drain(&mut s);
    assert_eq!(peek(&mut s, 2).as_array().unwrap().len(), 3);
    for mode in ["wrong_jev", "wrong_embed", "partial", "malformed"] {
        mock.mode(mode);
        let p = send(&mut s, 1, mode);
        assert!(s.step().is_err());
        assert!(s.action(2, Action::Explain { post: p }).is_err());
        assert!(!peek(&mut s, 2).to_string().contains(mode));
    }
    mock.verify();
}
#[test]
fn exhausted_budget_cannot_block_explicit_replies_or_mentions() {
    let mock = Mock::new();
    let mut s = setup(&mock, Path::new(":memory:"), &[]);
    s.configure(
        Some(Arc::new(Engine::mock(mock.addr, DEFAULT_EMBED, 1).unwrap())),
        &[],
    )
    .unwrap();
    let p = send(&mut s, 2, "request");
    assert!(s.step().is_err());
    send(&mut s, 1, "@owner urgent");
    s.action(
        1,
        Action::Reply {
            parent: p,
            body: "reply".into(),
        },
    )
    .unwrap();
    assert_eq!(peek(&mut s, 2).as_array().unwrap().len(), 2);
    assert_eq!(mock.count("decisions"), 0);
}
