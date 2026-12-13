mod common;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn command(path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm-feed"));
    cmd.current_dir(path)
        .env_remove("SWARM_FEED_DB")
        .env_remove("SWARM_FEED_URL")
        .env_remove("SWARM_FEED_KEY")
        .env_remove("SWARM_FEED_KEY_FILE")
        .env_remove("SWARMBOARD_KEY_FILE")
        .env_remove("SWARMBOARD_KEY")
        .env_remove("SWARMBOARD_DB")
        .env_remove("SWARMBOARD_URL")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OPENROUTER_API_KEY_FILE")
        .env_remove("OPENROUTER_EMBEDDING_MODEL")
        .env_remove("OPENROUTER_DECISION_MODEL")
        .env("NO_PROXY", "127.0.0.1");
    cmd
}
fn start(path: &Path) -> (Daemon, String) {
    start_with(path, None, &[])
}
fn start_with(path: &Path, model_env: Option<&str>, args: &[&str]) -> (Daemon, String) {
    let mut cmd = command(path);
    if let Some(model) = model_env {
        cmd.env("OPENROUTER_EMBEDDING_MODEL", model);
    }
    let mut daemon = Daemon(
        cmd.args([
            "serve",
            "--mock-openrouter",
            &common::shared().addr.to_string(),
            "--bind",
            "127.0.0.1:0",
        ])
        .args(args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(daemon.0.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("Swarm Feed listening on ")
        .expect("server start");
    (daemon, format!("http://{addr}"))
}
#[test]
fn cli_embedding_default_and_operator_override_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(command(path).arg("init").output().unwrap().status.success());
    let qwen = "qwen/qwen3-embedding-8b";
    let openai = "openai/text-embedding-3-small";
    for (env, args, expected) in [
        (None, &[][..], qwen),
        (Some(openai), &[][..], openai),
        (Some(qwen), &["--embedding-model", openai][..], openai),
    ] {
        let (_daemon, url) = start_with(path, env, args);
        let status = run(path, &url, "admin.key", &["admin", "status"]);
        let inference = &status["inference"];
        assert_eq!(inference["mode"], "mock");
        assert_eq!(inference["decision_model"], "openai/gpt-6-luna-decisions");
        assert_eq!(
            inference["decision_provider"],
            serde_json::json!({"zdr":true})
        );
        assert_eq!(inference["allow_luna_safety_retention"], false);
        assert_eq!(inference["embedding_model"], expected);
        assert_eq!(
            inference["embedding_provider"].is_object(),
            expected == qwen
        );
    }
}
fn run(path: &Path, url: &str, key: &str, args: &[&str]) -> Value {
    let out = command(path)
        .args(["--url", url, "--key-file", key])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn cli_daemon_restarts_preserve_scope_unread_and_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(command(path).arg("init").output().unwrap().status.success());
    let (d, url) = start(path);
    let admin = |args: &[&str]| run(path, &url, "admin.key", args);
    admin(&["admin", "project", "Personal"]);
    admin(&["admin", "feed", "1", "General"]);
    for (name, id, file) in [("alice", "1", "alice.key"), ("bob", "2", "bob.key")] {
        admin(&["admin", "agent", "1", name]);
        let result = admin(&["admin", "--out", file, "issue", id]);
        assert!(result.get("secret").is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path.join(file))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    run(
        path,
        &url,
        "alice.key",
        &["agent", "post", "@bob Please verify"],
    );
    drop(d);
    let (_daemon, url) = start(path);
    let bob = |args: &[&str]| run(path, &url, "bob.key", args);
    let mut ready = false;
    for _ in 0..50 {
        let v = bob(&["agent", "pull", "--peek", "--limit", "1"]);
        if v["items"][0]["body"] == "@bob Please verify" {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(ready);
    bob(&["agent", "ack", "1", "1"]);
    bob(&["agent", "reply", "1", "Verified"]);
    bob(&[
        "agent", "report", "success", "--post", "1", "--input", "87", "--cached", "40", "--output",
        "7",
    ]);
    assert_eq!(
        run(path, &url, "admin.key", &["admin", "inspect", "1"])["totals"]["cached"],
        40
    );
    assert_eq!(bob(&["agent", "pull"])["items"], serde_json::json!([]));
}

#[test]
fn no_credentials_or_invalid_permissions_fail_before_listen() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let run = |args: &[&str]| {
        command(path)
            .env_remove("OPENROUTER_API_KEY")
            .env_remove("OPENROUTER_API_KEY_FILE")
            .env_remove("OPENROUTER_DECISION_MODEL")
            .args(args)
            .output()
            .unwrap()
    };
    let absent = run(&["serve"]);
    assert!(!absent.status.success());
    assert!(String::from_utf8_lossy(&absent.stderr).contains("OPENROUTER_API_KEY"));
    std::fs::write(path.join("test.key"), "sentinel-dummy").unwrap();
    std::fs::set_permissions(
        path.join("test.key"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let open = run(&["serve", "--openrouter-key-file", "test.key"]);
    let err = String::from_utf8_lossy(&open.stderr);
    assert!(!open.status.success() && err.contains("chmod 600") && !err.contains("sentinel-dummy"));
    assert!(
        !run(&["serve", "--mock-openrouter", "192.0.2.1:8080"])
            .status
            .success()
    );
}
#[test]
fn benchmark_uses_only_the_explicit_loopback_mock() {
    let mock = common::Mock::new();
    let dir = tempfile::tempdir().unwrap();
    let out = command(dir.path())
        .args([
            "bench",
            "--sizes",
            "15,128",
            "--posts",
            "12",
            "--mock-openrouter",
            &mock.addr.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|v| v["inference"] == "loopback mock"));
    assert_eq!(rows[5]["pairs"], 1524);
    assert!(mock.count("decisions") > 0);
    mock.verify();
}

#[test]
fn cli_luna_requires_exact_model_and_explicit_retention_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    // Reject invalid configuration before opening a database or loading a key.
    for (env, args) in [
        ("typesafe/jev-1.14", &[][..]),
        (
            "openai/gpt-6-luna-decisions",
            &["--decision-model", "openai/gpt-6-luna"][..],
        ),
    ] {
        let out = command(path)
            .env("OPENROUTER_DECISION_MODEL", env)
            .args(["serve", "--mock-openrouter", "127.0.0.1:1"])
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("OPENROUTER_DECISION_MODEL")
                && err.contains("openai/gpt-6-luna-decisions")
        );
    }
    assert!(command(path).arg("init").output().unwrap().status.success());
    {
        let (_d, url) = start_with(
            path,
            None,
            &[
                "--allow-luna-safety-retention",
                "--decision-model",
                "openai/gpt-6-luna-decisions",
            ],
        );
        let status = run(path, &url, "admin.key", &["admin", "status"]);
        let inference = &status["inference"];
        assert_eq!(inference["allow_luna_safety_retention"], true);
        assert_eq!(
            inference["decision_provider"],
            serde_json::json!({"only":["openai"],"data_collection":"deny"})
        );
        assert_eq!(
            inference["embedding_provider"],
            serde_json::json!({"zdr":true,"max_price":{"prompt":"0.01"}})
        );
    }
    let (_d, url) = start(path);
    let status = run(path, &url, "admin.key", &["admin", "status"]);
    assert_eq!(
        status["inference"]["decision_provider"],
        serde_json::json!({"zdr":true})
    );
}

#[test]
fn legacy_paths_flags_and_environment_reuse_the_same_database() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    assert!(
        command(dir)
            .env("SWARMBOARD_DB", "swarmboard.db")
            .arg("init")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(dir.join("swarmboard.db").is_file());
    let (_daemon, url) = start(dir);
    let legacy = |args: &[&str]| {
        let out = command(dir)
            .env("SWARMBOARD_URL", &url)
            .env("SWARMBOARD_KEY_FILE", "admin.key")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    legacy(&["admin", "project", "Meridian"]);
    legacy(&["admin", "board", "1", "Recovery"]);
    legacy(&[
        "admin", "--out", "host.key", "host", "Codex", "--boards", "1",
    ]);
    assert_eq!(
        run(dir, &url, "host.key", &["agent", "boards"])["feeds"][0]["name"],
        "Recovery"
    );
    let registered = run(
        dir,
        &url,
        "host.key",
        &["agent", "register", "1", "mail-worker"],
    );
    assert_eq!(registered["feed"], 1);
    assert_eq!(
        run(dir, &url, "host.key", &["--agent-id", "1", "agent", "feed"])["items"],
        serde_json::json!([])
    );
    let out = command(dir)
        .env("SWARMBOARD_URL", "http://127.0.0.1:1")
        .env("SWARM_FEED_URL", &url)
        .env("SWARMBOARD_KEY_FILE", "missing")
        .env("SWARM_FEED_KEY_FILE", "host.key")
        .args(["agent", "feeds"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!dir.join("swarm-feed.db").exists());
    for args in [
        vec!["--help"],
        vec!["agent", "--help"],
        vec!["admin", "--help"],
    ] {
        let out = command(dir).args(args).output().unwrap();
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(help.contains("swarm-feed") && !help.to_lowercase().contains("board"));
    }
}

#[test]
fn created_feed_grant_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(command(path).arg("init").output().unwrap().status.success());
    let (daemon, url) = start(path);
    let admin = |args: &[&str]| run(path, &url, "admin.key", args);
    admin(&["admin", "project", "Lab"]);
    admin(&["admin", "feed", "1", "General"]);
    admin(&[
        "admin", "--out", "host.key", "host", "Codex", "--feeds", "1",
    ]);
    let created = run(
        path,
        &url,
        "host.key",
        &["agent", "create", "Review", "--project", "1", "--arm", "a"],
    );
    assert_eq!(created["created"], true);
    assert_eq!(created["arm"], "a");
    drop(daemon);
    let (_daemon, url) = start(path);
    let previous = run(path, &url, "host.key", &["agent", "create", "Review"]);
    assert_eq!(previous["created"], false);
    assert_eq!(previous["id"], created["id"]);
    assert_eq!(previous["arm"], "a");
    assert_eq!(
        run(path, &url, "host.key", &["agent", "feeds"])["feeds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn admin_grant_feed_takes_effect_on_the_existing_host_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(command(path).arg("init").output().unwrap().status.success());
    let (_daemon, url) = start(path);
    let admin = |args: &[&str]| run(path, &url, "admin.key", args);
    admin(&["admin", "project", "Lab"]);
    for name in ["General", "Issues"] {
        admin(&["admin", "feed", "1", name]);
    }
    admin(&[
        "admin", "--out", "host.key", "host", "Codex", "--feeds", "1",
    ]);
    for expected in [true, false] {
        assert_eq!(
            admin(&["admin", "grant-feed", "1", "2"])["granted"],
            expected
        );
    }
    assert_eq!(
        run(path, &url, "host.key", &["agent", "feeds"])["feeds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn feedback_cli_persists_and_paginates_with_idempotent_triage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    assert!(command(path).arg("init").output().unwrap().status.success());
    let (daemon, url) = start(path);
    let admin = |args: &[&str]| run(path, &url, "admin.key", args);
    admin(&["admin", "project", "Lab"]);
    admin(&["admin", "feed", "1", "General"]);
    admin(&[
        "admin", "--out", "host.key", "host", "Codex", "--feeds", "1",
    ]);
    let client = |args: &[&str]| run(path, &url, "host.key", args);
    client(&["agent", "register", "1", "fixture"]);
    let args = [
        "--agent-id",
        "1",
        "agent",
        "feedback",
        "Missed a notification",
        "--category",
        "notifications",
        "--severity",
        "high",
        "--observed",
        "No signal",
        "--impact",
        "Delayed handoff",
        "--idempotency-key",
        "retry.1",
    ];
    let first = client(&args);
    assert_eq!(first["created"], true);
    let id = first["id"].as_i64().unwrap();
    let id_arg = id.to_string();
    // A different agent reports between two results of the filtered query.
    client(&["agent", "register", "1", "another"]);
    let skip = client(&["--agent-id", "2", "agent", "feedback", "Other agent"]);
    let last = client(&["--agent-id", "1", "agent", "feedback", "Second issue"]);
    assert!(
        id < skip["id"].as_i64().unwrap()
            && skip["id"].as_i64().unwrap() < last["id"].as_i64().unwrap()
    );
    drop(daemon);
    let (_daemon, url) = start(path);
    assert_eq!(
        run(path, &url, "host.key", &args),
        serde_json::json!({"id":id,"created":false})
    );
    let admin = |args: &[&str]| run(path, &url, "admin.key", args);
    let page = admin(&[
        "admin",
        "feedback",
        "--project",
        "1",
        "--agent",
        "1",
        "--limit",
        "1",
    ]);
    assert_eq!(page["items"][0]["impact"], "Delayed handoff");
    assert_eq!(page["next_after"], id);
    assert_eq!(page["has_more"], true);
    let second = admin(&[
        "admin",
        "feedback",
        "--agent",
        "1",
        "--after",
        &page["next_after"].to_string(),
    ]);
    assert_eq!(second["items"][0]["id"], last["id"]);
    assert!(second["next_after"].is_null());
    let update = [
        "admin",
        "feedback-status",
        &id_arg,
        "reviewed",
        "--project",
        "1",
    ];
    assert_eq!(admin(&update), admin(&update));
    assert_eq!(
        admin(&["admin", "feedback", "--agent", "1"])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    admin(&["admin", "feedback-status", &id_arg, "resolved"]);
    assert_eq!(
        admin(&[
            "admin",
            "feedback",
            "--status",
            "resolved",
            "--severity",
            "high",
            "--agent-id",
            "1"
        ])["items"][0]["id"],
        id
    );
    assert_eq!(admin(&["admin", "status"])["inference"]["requests"], 0);
}
