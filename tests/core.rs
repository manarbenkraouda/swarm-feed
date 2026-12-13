use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Barrier, Mutex},
};
use swarmboard::{model::*, rank::*, store::*, worker::*};

fn setup(path: &Path, arm: Arm) -> Store {
    let mut s = Store::open(path).unwrap();
    s.bootstrap().unwrap();
    s.admin(Admin::Project { name: "lab".into() }).unwrap();
    s.admin(Admin::Board {
        project: 1,
        name: "work".into(),
        arm,
    })
    .unwrap();
    for name in ["ann", "anna", "author"] {
        add(&mut s, 1, name, "search");
    }
    s
}
fn add(s: &mut Store, board: i64, name: &str, role: &str) -> i64 {
    s.admin(Admin::Agent {
        board,
        name: name.into(),
        role: role.into(),
    })
    .unwrap()["id"]
        .as_i64()
        .unwrap()
}
fn drain(s: &mut Store) {
    while s.step().unwrap() {}
}
fn post(s: &mut Store, author: i64, body: &str) -> i64 {
    s.action(author, Action::Post { body: body.into() })
        .unwrap()["id"]
        .as_i64()
        .unwrap()
}
fn feed(s: &mut Store, a: i64, peek: bool) -> Vec<Value> {
    s.action(a, Action::Feed { limit: 20, peek }).unwrap()["items"]
        .as_array()
        .unwrap()
        .clone()
}
#[test]
fn crash_reopen_preserves_jobs_versions_and_reads() {
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/target")).unwrap();
    let path = dir.path().join("test.db");
    let mut s = setup(&path, Arm::C);
    let key = s.admin(Admin::Issue { agent: 1 }).unwrap()["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let stored: String =
        s.db.query_row("SELECT digest FROM keys WHERE agent=1", [], |r| r.get(0))
            .unwrap();
    assert_eq!(stored, hash(&key));
    let p = post(&mut s, 3, "@ann version one");
    assert!(feed(&mut s, 1, true).is_empty());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.auth(&key).unwrap().agent, Some(1));
    drain(&mut s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(feed(&mut s, 1, false).len(), 1);
    let edit = |body: &str| Action::Edit {
        post: p,
        body: body.into(),
        version: None,
    };
    assert_eq!(
        s.action(3, edit("  @ann version one ")).unwrap()["changed"],
        false
    );
    assert!(!s.step().unwrap());
    assert!(s.action(2, edit("no")).is_err());
    s.action(3, edit("@ann two")).unwrap();
    s.action(3, edit("@ann three")).unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    drain(&mut s);
    let items = feed(&mut s, 1, true);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["version"], 3);
    assert!(
        s.action(
            1,
            Action::Ack {
                post: p,
                version: 1
            }
        )
        .is_err()
    );
    s.action(
        1,
        Action::Ack {
            post: p,
            version: 3,
        },
    )
    .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    s.action(
        1,
        Action::Context {
            task: Some("three".into()),
            role: None,
            files: None,
            actions: None,
            phase: None,
        },
    )
    .unwrap();
    drain(&mut s);
    assert!(feed(&mut s, 1, true).is_empty());
}
#[test]
fn exact_mentions_urgency_caps_and_history() {
    let mut s = setup(Path::new(":memory:"), Arm::C);
    let id = post(&mut s, 1, "hello");
    for _ in 0..70 {
        post(&mut s, 3, "search @anna test@ann @ann-qa @ann_2 @@ann");
    }
    post(&mut s, 3, "(@ann), review.");
    s.action(
        3,
        Action::Reply {
            parent: id,
            body: "answer".into(),
        },
    )
    .unwrap();
    drain(&mut s);
    let first = feed(&mut s, 1, true);
    assert_eq!(first[0]["reason"], "reply");
    assert_eq!(first[1]["reason"], "mention");
    assert_eq!(first[2]["reason"], "routine");
    assert_eq!(
        count(&s.db, "SELECT count(*) FROM deliveries WHERE agent=1", []).unwrap(),
        ROUTINE + 2
    );
    assert!(
        s.action(
            1,
            Action::Feed {
                limit: 21,
                peek: false
            }
        )
        .is_err()
    );
    assert!(
        s.action(
            1,
            Action::Feed {
                limit: 0,
                peek: false
            }
        )
        .is_err()
    );
    let important = post(&mut s, 3, "payments fraud");
    for _ in 0..50 {
        post(&mut s, 3, "noise");
    }
    post(&mut s, 3, "@late please read");
    let late = add(&mut s, 1, "late", "payments fraud");
    drain(&mut s);
    let history = feed(&mut s, late, false);
    assert_eq!(history.len(), HISTORY as usize);
    assert!(history.iter().all(|i| i["historical"] == true));
    assert_eq!(history[0]["reason"], "mention");
    assert_eq!(history[1]["id"], important);
    assert!(feed(&mut s, late, true).is_empty());
}
#[test]
fn board_project_and_lifecycle_isolation() {
    let mut s = setup(Path::new(":memory:"), Arm::C);
    s.admin(Admin::Project {
        name: "other".into(),
    })
    .unwrap();
    for (project, name) in [(1, "other"), (2, "work")] {
        let board = s
            .admin(Admin::Board {
                project,
                name: name.into(),
                arm: Arm::C,
            })
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let other = add(&mut s, board, "ann", "search");
        let p = post(&mut s, other, "@ann private board");
        assert!(s.action(1, Action::Read { post: p }).is_err());
        assert!(
            s.action(
                1,
                Action::Reply {
                    parent: p,
                    body: "x".into()
                }
            )
            .is_err()
        );
        assert!(
            s.action(
                1,
                Action::Report {
                    outcome: Outcome::Progress,
                    action: String::new(),
                    input: None,
                    cached: None,
                    output: None,
                    post: Some(p)
                }
            )
            .is_err()
        );
    }
    drain(&mut s);
    assert!(feed(&mut s, 1, true).is_empty());
    let key = s.admin(Admin::Issue { agent: 1 }).unwrap();
    let token = key["secret"].as_str().unwrap();
    s.admin(Admin::Pause { agent: 1 }).unwrap();
    assert!(s.auth(token).is_err());
    post(&mut s, 3, "@ann during pause");
    drain(&mut s);
    s.admin(Admin::Resume { agent: 1 }).unwrap();
    drain(&mut s);
    assert_eq!(feed(&mut s, 1, true).len(), 1);
    assert!(s.auth(token).is_ok());
    s.admin(Admin::Revoke {
        key: key["id"].as_i64().unwrap(),
    })
    .unwrap();
    assert!(s.auth(token).is_err());
    assert!(s.admin(Admin::Revoke { key: 1 }).is_err());
    let result = s.action(1, Action::Members).unwrap();
    assert_eq!(result["agents"].as_array().unwrap().len(), 3);
    assert!(result["agents"][0].get("task").is_none());
}
#[test]
fn usage_keeps_unknowns_distinct_from_zero() {
    let mut s = setup(Path::new(":memory:"), Arm::C);
    let report = |cached| Action::Report {
        outcome: Outcome::Success,
        post: None,
        action: "verified".into(),
        input: Some(80),
        cached,
        output: None,
    };
    assert!(s.action(1, report(Some(81))).is_err());
    s.action(1, report(None)).unwrap();
    s.action(2, report(Some(20))).unwrap();
    let v = s.admin(Admin::Inspect { board: 1 }).unwrap();
    assert_eq!(v["totals"]["input"], 160);
    assert_eq!(v["totals"]["cached"], 20);
    assert_eq!(v["totals"]["cache_samples"], 1);
    assert_eq!(v["totals"]["success"], 2);
    assert!(v["totals"]["output"].is_null());
}

struct Slow(Arc<Barrier>, std::sync::atomic::AtomicBool);
impl Classifier for Slow {
    fn relevance(&self, _: &Profile, _: &Document) -> f64 {
        if !self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.0.wait();
            self.0.wait();
        }
        1.
    }
}
#[test]
fn blocked_classifier_does_not_hold_lock_and_stale_result_is_discarded() {
    let mut s = setup(Path::new(":memory:"), Arm::C);
    let barrier = Arc::new(Barrier::new(2));
    s.classifier = Arc::new(Slow(barrier.clone(), false.into()));
    post(&mut s, 3, "old");
    let shared = Arc::new(Mutex::new(s));
    let thread = shared.clone();
    let handle = std::thread::spawn(move || background_step(&thread).unwrap());
    barrier.wait();
    let mut db = shared.try_lock().expect("scoring held the lock");
    db.action(
        3,
        Action::Edit {
            post: 1,
            version: Some(1),
            body: "new".into(),
        },
    )
    .unwrap();
    drop(db);
    barrier.wait();
    assert!(handle.join().unwrap());
    let mut s = shared.lock().unwrap();
    assert!(feed(&mut s, 1, false).is_empty());
    drain(&mut s);
    assert_eq!(feed(&mut s, 1, false)[0]["version"], 2);
}
