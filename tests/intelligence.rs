mod common;
use common::Mock;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
};
use swarm_feed::{intelligence::index_step, model::*, provider::*, store::*};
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
    assert_eq!(count(&s.db, "PRAGMA user_version", []).unwrap(), 3);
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
    for mode in [
        "decision_alias:typesafe/jev-1.14-20261014",
        "wrong_embed",
        "partial",
        "malformed",
    ] {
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

#[test]
fn embedding_identity_policy_and_width_are_specific_to_requested_model() {
    let mock = Mock::new();
    let qwen = mock.engine();
    let openai = Engine::mock(mock.addr, "openai/text-embedding-3-small", 100).unwrap();
    let other = Engine::mock(mock.addr, "test/new", 100).unwrap();
    assert_eq!(DEFAULT_EMBED, "qwen/qwen3-embedding-8b");
    assert_eq!(
        qwen.status()["embedding_provider"],
        json!({"zdr":true,"max_price":{"prompt":"0.01"}})
    );
    assert!(openai.status()["embedding_provider"].is_null());
    let probe = |engine: &Engine, alias: &str| {
        mock.mode(&format!("alias:{alias}"));
        engine.encode(&["vehicle".into(), "panel".into()])
    };
    for alias in [
        DEFAULT_EMBED,
        "Qwen/Qwen3-Embedding-8B",
        "Qwen3-Embedding-8B",
        "qwen3-embedding-8b",
    ] {
        let v = probe(&qwen, alias).unwrap();
        assert_eq!((v[0].len(), v[1].len()), (4096, 4096));
        assert_eq!((v[0][0], v[1][1]), (1., 1.));
    }
    for bad in [
        "qwen/qwen3-embedding-4b",
        "other/Qwen3-Embedding-8B",
        "Qwen3-Embedding-8B-extra",
        "text-embedding-3-small",
        "openai/text-embedding-3-small",
        "",
    ] {
        assert!(probe(&qwen, bad).is_err(), "{bad}");
    }
    mock.mode("short_qwen");
    assert!(
        qwen.encode(&["probe".into()])
            .unwrap_err()
            .to_string()
            .contains("4096")
    );
    for alias in ["openai/text-embedding-3-small", "text-embedding-3-small"] {
        assert_eq!(probe(&openai, alias).unwrap()[0].len(), 1536);
    }
    assert!(probe(&openai, "qwen3-embedding-8b").is_err());
    assert!(probe(&other, "new").is_err());
    assert!(probe(&other, "test/new").is_ok());
    mock.verify();
}

#[test]
fn openai_to_qwen_restart_separates_vectors_and_requires_graph_refresh() {
    let mock = Mock::new();
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("switch.db");
    let roots = [format!("1={}/fixtures/impact", env!("CARGO_MANIFEST_DIR"))];
    let old = Arc::new(Engine::mock(mock.addr, "openai/text-embedding-3-small", 100).unwrap());
    assert_eq!(
        old.cache_id,
        "mock:openai/text-embedding-3-small:descriptor-v1"
    );
    let mut store = Store::open(&db_path).unwrap();
    store.configure(Some(old.clone()), &roots).unwrap();
    store
        .admin(Admin::Project {
            name: "fixture".into(),
        })
        .unwrap();
    board(&mut store, 1);
    let db = Mutex::new(store);
    assert_eq!(refresh(&db)["encoded"], 4);
    let mut store = db.into_inner().unwrap();
    snapshot(&mut store, 2, "paint");
    let post = send(&mut store, 1, "seal");
    drain(&mut store);
    assert_eq!(
        why(&mut store, 2, post)["evidence"]["dependency_distance"],
        2
    );
    drop(store);

    let mut store = Store::open(&db_path).unwrap();
    let new = mock.engine();
    store.configure(Some(new.clone()), &roots).unwrap();
    let status = store.admin(Admin::Status).unwrap();
    assert_eq!(status["projects"][0]["index"]["status"], "refresh required");
    assert_eq!(status["projects"][0]["index"]["files"], 0);
    assert!(store.action(2, Action::Explain { post }).is_err());
    assert!(peek(&mut store, 2).as_array().unwrap().is_empty());
    let before = mock.count("embeddings");
    drain(&mut store);
    assert_eq!(mock.count("embeddings"), before + 1);
    assert!(why(&mut store, 2, post)["evidence"]["dependency_distance"].is_null());
    for (model, width) in [(&old.cache_id, 1536), (&new.cache_id, 4096)] {
        let cached = rows(
            &store.db,
            "SELECT vector FROM embeddings WHERE model=?",
            [model],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .unwrap();
        assert_eq!(cached.len(), 2);
        for bytes in cached {
            assert_eq!(postcard::from_bytes::<Vector>(&bytes).unwrap().len(), width);
        }
    }
    let db = Mutex::new(store);
    let stats = refresh(&db);
    assert_eq!(stats["encoded"], 4);
    assert_eq!(stats["reused"], 0);
    assert_eq!(stats["model"], new.cache_id);
    let mut store = db.into_inner().unwrap();
    drain(&mut store);
    let decision = why(&mut store, 2, post);
    assert_eq!(decision["evidence"]["dependency_distance"], 2);
    assert_eq!(decision["embedding_model"], DEFAULT_EMBED);
    assert_eq!(decision["decision_model"], "openai/gpt-6-luna-decisions");
    mock.verify();
}

#[test]
fn luna_contract_profiles_and_qwen_are_isolated() {
    for safety in [false, true] {
        let mock = Mock::new();
        mock.script
            .expect_safety_retention
            .store(safety, Ordering::Relaxed);
        let mut s = setup(&mock, Path::new(":memory:"), &[]);
        let route = if safety {
            s.configure(
                Some(Arc::new(
                    Engine::mock(mock.addr, DEFAULT_EMBED, 100)
                        .unwrap()
                        .with_luna_safety_retention(),
                )),
                &[],
            )
            .unwrap();
            json!({"only":["openai"],"data_collection":"deny"})
        } else {
            json!({"zdr":true})
        };
        snapshot(&mut s, 2, "account recovery");
        let p = send(&mut s, 1, "reset link");
        drain(&mut s);
        let decision = why(&mut s, 2, p);
        assert_eq!(decision["decision_model"], "openai/gpt-6-luna-decisions");
        assert_eq!(
            decision["evidence"]["decision_response_model"],
            "openai/gpt-6-luna-decisions-20261006"
        );
        assert_eq!(decision["evidence"]["decision_provider"], route);
        let calls = mock.script.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "/api/v1/embeddings");
        assert_eq!(calls[0].1["model"], "qwen/qwen3-embedding-8b");
        assert_eq!(
            calls[0].1["provider"],
            json!({"zdr":true,"max_price":{"prompt":"0.01"}})
        );
        assert_eq!(calls[1].0, "/api/alpha/decisions");
        let request = &calls[1].1;
        assert_eq!(request["model"], "openai/gpt-6-luna-decisions");
        assert_eq!(request["provider"], route);
        assert_eq!(request["questions"]["pair_0"]["type"], "noul");
        assert_eq!(
            request["state"]["pair_0"]["context"]["goal"],
            "account recovery"
        );
        assert_eq!(request["state"]["pair_0"]["post"], "reset link");
        mock.verify();
    }
}

#[test]
fn rejects_unrelated_or_unverified_luna_responses_and_redacts_404() {
    let mock = Mock::new();
    let mut s = setup(&mock, Path::new(":memory:"), &[]);
    mock.mode("data_policy");
    let p = send(&mut s, 1, "pending");
    assert!(s.step().is_err());
    let status = s.admin(Admin::Status).unwrap();
    let err = status["inference"]["last_failure"].as_str().unwrap();
    assert!(err.contains("404") && err.contains("data policy") && err.contains("ZDR"));
    assert!(!status.to_string().contains("private-sentinel"));
    for mode in [
        "ordinary_404",
        "decision_alias:openai/gpt-6-luna",
        "decision_alias:openai/gpt-6-luna-decisions-20261007",
        "decision_alias:typesafe/jev-1.14",
        "refused",
        "bad_probability",
        "malformed",
        "partial",
    ] {
        mock.mode(mode);
        s.admin(Admin::Retry).unwrap();
        let err = s.step().unwrap_err().to_string();
        if mode == "ordinary_404" {
            assert_eq!(err, "OpenRouter HTTP 404");
        }
        assert!(peek(&mut s, 2).as_array().unwrap().is_empty());
        assert!(s.action(2, Action::Explain { post: p }).is_err());
    }
    mock.mode("decision_alias:openai/gpt-6-luna-decisions");
    s.admin(Admin::Retry).unwrap();
    drain(&mut s);
    assert_eq!(
        why(&mut s, 2, p)["evidence"]["decision_response_model"],
        "openai/gpt-6-luna-decisions"
    );
    assert_eq!(mock.count("embeddings"), 1);
    mock.verify();
}

#[test]
fn jev_upgrade_clears_active_and_paused_scores_and_reuses_qwen() {
    let mock = Mock::new();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("migration.db");
    let roots = [format!("1={}/fixtures/impact", env!("CARGO_MANIFEST_DIR"))];
    let db = Mutex::new(setup(&mock, &path, &roots));
    assert_eq!(refresh(&db)["encoded"], 4);
    let mut store = db.into_inner().unwrap();
    let paused = store
        .admin(Admin::Agent {
            board: 1,
            name: "paused".into(),
            role: "".into(),
        })
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    for a in [2, paused] {
        snapshot(&mut store, a, "paint");
    }
    let routine = send(&mut store, 1, "seal");
    let urgent = send(&mut store, 1, "@owner @paused attention");
    let read = send(&mut store, 1, "prior message");
    drain(&mut store);
    store
        .action(
            2,
            Action::Ack {
                post: read,
                version: 1,
            },
        )
        .unwrap();
    store.admin(Admin::Pause { agent: paused }).unwrap();
    // Seed the actual previous policy identity and stale rows, including a
    // partially staged backfill and a permanently blocked per-post job.
    store.db.execute_batch("UPDATE policy SET version='typesafe/jev-1.14:mock:qwen/qwen3-embedding-8b:descriptor-v1:policy-v1';
        UPDATE decisions SET probability=0.123,evidence='{}';
        UPDATE deliveries SET score=0.123;
        INSERT INTO candidates SELECT agent,post,version,priority,score FROM deliveries;
        INSERT INTO jobs(board,post,attempts,failure) VALUES(1,1,3,'old failure');").unwrap();
    let before = mock.count("embeddings");
    let graph: Vec<u8> = store
        .db
        .query_row("SELECT snapshot FROM project_graph", [], |r| r.get(0))
        .unwrap();
    let prior_ids = rows(
        &store.db,
        "SELECT id FROM deliveries WHERE priority>0 ORDER BY id",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap();
    assert_eq!(prior_ids.len(), 2);
    drop(store);
    let mut s = Store::open(&path).unwrap();
    s.configure(Some(mock.engine()), &[]).unwrap();
    assert_eq!(
        count(&s.db, "SELECT count(*) FROM decisions", []).unwrap(),
        0
    );
    assert_eq!(
        count(&s.db, "SELECT count(*) FROM candidates", []).unwrap(),
        0
    );
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM deliveries WHERE priority=0 OR score!=1.0",
            []
        )
        .unwrap(),
        0
    );
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM jobs WHERE agent=? OR attempts>0",
            [paused]
        )
        .unwrap(),
        0
    );
    assert_eq!(
        rows(&s.db, "SELECT id FROM deliveries ORDER BY id", [], |r| r
            .get::<_, i64>(0))
        .unwrap(),
        prior_ids
    );
    assert_eq!(peek(&mut s, 2)[0]["id"], urgent);
    assert!(s.action(2, Action::Explain { post: routine }).is_err());
    drain(&mut s);
    assert_eq!(
        why(&mut s, 2, routine)["evidence"]["dependency_distance"],
        2
    );
    assert_eq!(peek(&mut s, 2).as_array().unwrap().len(), 2);
    assert_eq!(
        count(
            &s.db,
            "SELECT count(*) FROM decisions WHERE agent=?",
            [paused]
        )
        .unwrap(),
        0
    );
    s.admin(Admin::Resume { agent: paused }).unwrap();
    assert_eq!(peek(&mut s, paused).as_array().unwrap().len(), 1);
    drain(&mut s);
    assert_eq!(why(&mut s, paused, routine)["probability"], 0.96);
    assert_eq!(
        why(&mut s, paused, routine)["decision_model"],
        "openai/gpt-6-luna-decisions"
    );
    assert_eq!(
        s.db.query_row("SELECT snapshot FROM project_graph", [], |r| r
            .get::<_, Vec<u8>>(0))
            .unwrap(),
        graph
    );
    assert_eq!(mock.count("embeddings"), before);
    s.configure(Some(mock.engine()), &[]).unwrap();
    assert!(!s.step().unwrap());
    mock.verify();
}

#[test]
fn feedback_migration_from_v2_preserves_existing_work_without_inference() {
    let mock = Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../src/schema.sql")).unwrap();
    db.execute_batch(include_str!("../src/migration1.sql"))
        .unwrap();
    db.execute_batch(include_str!("../src/migration2.sql"))
        .unwrap();
    db.execute_batch("INSERT INTO projects(id,name) VALUES(9,'Project');
        INSERT INTO boards(id,project,name,arm) VALUES(5,9,'Feed','c');
        INSERT INTO hosts VALUES(8,'team');
        INSERT INTO host_boards VALUES(8,5);
        INSERT INTO agents(id,board,name,role,host,external_id) VALUES(7,5,'worker','test',8,'stable');
        INSERT INTO posts(id,board,author,body) VALUES(1,5,7,'message');
        INSERT INTO reads VALUES(7,1,1);").unwrap();
    db.execute(
        "INSERT INTO keys(digest,host) VALUES(?,8)",
        [hash("fixture-only")],
    )
    .unwrap();
    drop(db);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(count(&store.db, "PRAGMA user_version", []).unwrap(), 3);
    assert_eq!(store.auth("fixture-only").unwrap().host, Some(8));
    let input = || {
        serde_json::from_value::<Action>(
            json!({"op":"feedback","message":"Missing timestamp","idempotency_key":"time-1"}),
        )
        .unwrap()
    };
    store.configure(Some(mock.engine()), &[]).unwrap();
    drain(&mut store);
    assert_eq!(store.action(7, input()).unwrap()["created"], true);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.action(7, input()).unwrap()["created"], false);
    let page = store.admin(Admin::Feedback(Default::default())).unwrap();
    let row = &page["items"][0];
    assert_eq!(
        (
            row["project"].as_i64(),
            row["feed"].as_i64(),
            row["agent_id"].as_i64()
        ),
        (Some(9), Some(5), Some(7))
    );
    for (table, n) in [
        ("posts", 1),
        ("reads", 1),
        ("host_boards", 1),
        ("feedback", 1),
        ("jobs", 0),
        ("reports", 0),
        ("decisions", 0),
        ("deliveries", 0),
    ] {
        assert_eq!(
            count(&store.db, &format!("SELECT count(*) FROM {table}"), []).unwrap(),
            n
        );
    }
    assert!(mock.script.calls.lock().unwrap().is_empty());
}
