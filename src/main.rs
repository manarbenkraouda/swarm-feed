use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use reqwest::{Client, Response};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use swarm_feed::{
    model::{Action, Admin},
    server::App,
    store::{Store, count},
};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(
    version,
    about = "Swarm Feed routes relevant updates to each agent’s ranked inbox"
)]
struct Cli {
    /// SQLite file. Defaults to swarm-feed.db on new installs.
    #[arg(long, global = true, env = "SWARM_FEED_DB")]
    db: Option<PathBuf>,
    /// Server origin. Defaults to http://127.0.0.1:8780.
    #[arg(long, global = true, env = "SWARM_FEED_URL")]
    url: Option<String>,
    /// Read a credential from a file, or set SWARM_FEED_KEY.
    #[arg(long, global = true, env = "SWARM_FEED_KEY_FILE")]
    key_file: Option<PathBuf>,
    /// Select a host-owned agent for this invocation.
    #[arg(long, global = true)]
    agent_id: Option<i64>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Initialize once. Writes a new owner-only admin key file.
    Init {
        #[arg(long, default_value = "admin.key")]
        out: PathBuf,
    },
    /// Run the daemon. Specify the exact public origin behind a TLS proxy.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8780")]
        bind: SocketAddr,
        #[arg(long)]
        origin: Option<String>,
        #[arg(long, env = "OPENROUTER_API_KEY_FILE")]
        openrouter_key_file: Option<PathBuf>,
        #[arg(long,env="OPENROUTER_EMBEDDING_MODEL",default_value=swarm_feed::provider::DEFAULT_EMBED)]
        embedding_model: String,
        /// Only openai/gpt-6-luna-decisions is supported. Remove old Jev overrides.
        #[arg(long,env="OPENROUTER_DECISION_MODEL",default_value=swarm_feed::provider::LUNA)]
        decision_model: String,
        /// Allow OpenAI Safety Retention for Luna only. Embedding routing stays unchanged.
        #[arg(long)]
        allow_luna_safety_retention: bool,
        #[arg(long, default_value_t = 2000)]
        request_limit: u64,
        /// Allow refresh for PROJECT_ID=/absolute/repository. Repeat for other projects.
        #[arg(long)]
        repo: Vec<String>,
        /// Test only. Send a fixed dummy key to a loopback mock at IP:port.
        #[arg(long)]
        mock_openrouter: Option<SocketAddr>,
    },
    /// Manage projects, feeds, agents and keys.
    Admin {
        #[command(subcommand)]
        command: Admin,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Call a feed tool through Streamable HTTP MCP.
    Agent {
        #[command(subcommand)]
        command: Action,
    },
    /// Subscribe to inbox notifications. Prints the SSE wire stream.
    Watch,
    /// Run the synthetic comparison against a loopback mock only.
    Bench {
        #[arg(long, value_delimiter = ',', default_value = "15,128")]
        sizes: Vec<usize>,
        #[arg(long)]
        mock_openrouter: SocketAddr,
        #[arg(long, default_value_t = 240)]
        posts: usize,
    },
}

fn private_file(path: &Path) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).context("cannot create new private file")
}
async fn parse(r: Response) -> Result<Value> {
    let status = r.status();
    let body = r.text().await?;
    ensure!(status.is_success(), "HTTP {status}: {body}");
    let v: Value = serde_json::from_str(&body)?;
    if let Some(e) = v.get("error") {
        bail!("{e}")
    }
    Ok(v)
}
struct Mcp<'a> {
    client: &'a Client,
    url: String,
    token: &'a str,
    sid: String,
}
impl Mcp<'_> {
    fn request(&self, method: &str, params: Value, id: Option<u64>) -> reqwest::RequestBuilder {
        let mut v = json!({"jsonrpc":"2.0","method":method,"params":params});
        if let Some(i) = id {
            v["id"] = json!(i);
        }
        let mut req = self
            .client
            .post(&self.url)
            .bearer_auth(self.token)
            .timeout(Duration::from_secs(30))
            .header("accept", "application/json, text/event-stream");
        if !self.sid.is_empty() {
            req = req
                .header("mcp-session-id", &self.sid)
                .header("mcp-protocol-version", "2025-06-18");
        }
        req.json(&v)
    }
    async fn start(&mut self) -> Result<()> {
        let res=self.request("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"swarm-feed-cli","version":"1"}}),Some(1)).send().await?;
        let sid = res.headers().get("mcp-session-id").cloned();
        parse(res).await?;
        self.sid = sid.context("missing session")?.to_str()?.into();
        self.request("notifications/initialized", json!({}), None)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
    async fn call(&self, action: Action, agent_id: Option<i64>) -> Result<Value> {
        let mut args = serde_json::to_value(action)?;
        let name = if args["op"] == "feedback" {
            "feedback".to_owned()
        } else {
            format!("feed_{}", args["op"].as_str().unwrap())
        };
        args.as_object_mut()
            .unwrap()
            .retain(|k, v| k != "op" && !v.is_null());
        if let Some(agent) = agent_id {
            args["agent_id"] = json!(agent);
        }
        let res = parse(
            self.request("tools/call", json!({"name":name,"arguments":args}), Some(2))
                .send()
                .await?,
        )
        .await?;
        if res["result"]["isError"] == true {
            bail!("{}", res["result"]["content"][0]["text"])
        }
        Ok(res["result"]["structuredContent"].clone())
    }
    async fn watch(&self, agent_id: Option<i64>) -> Result<Value> {
        let uris = if let Some(a) = agent_id {
            vec![swarm_feed::host::inbox(a)]
        } else {
            let result = parse(
                self.request("resources/list", json!({}), Some(2))
                    .send()
                    .await?,
            )
            .await?;
            result["result"]["resources"]
                .as_array()
                .context("missing resources")?
                .iter()
                .filter_map(|v| v["uri"].as_str().map(str::to_owned))
                .collect()
        };
        ensure!(
            !uris.is_empty(),
            "no active inboxes, register an agent first"
        );
        for (i, uri) in uris.iter().enumerate() {
            parse(
                self.request(
                    "resources/subscribe",
                    json!({"uri":uri}),
                    Some(i as u64 + 3),
                )
                .send()
                .await?,
            )
            .await?;
        }
        let mut stream = self
            .client
            .get(&self.url)
            .bearer_auth(self.token)
            .header("mcp-session-id", &self.sid)
            .header("mcp-protocol-version", "2025-06-18")
            .header("accept", "text/event-stream")
            .send()
            .await?
            .error_for_status()?
            .bytes_stream();
        loop {
            tokio::select! {
                _=tokio::signal::ctrl_c()=>return Ok(json!({"closed":true})),
                next=stream.next()=>{let bytes=next.context("server closed stream")??;
                    let mut out=std::io::stdout().lock();out.write_all(&bytes)?;out.flush()?;}
            }
        }
    }
}

#[tokio::main(worker_threads = 3)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let db = cli
        .db
        .or_else(|| std::env::var_os("SWARMBOARD_DB").map(PathBuf::from))
        .unwrap_or_else(|| {
            let path = PathBuf::from("swarm-feed.db");
            let previous = PathBuf::from("swarmboard.db");
            if !path.exists() && previous.is_file() {
                previous
            } else {
                path
            }
        });
    match cli.command {
        Command::Init { out } => {
            ensure!(!db.exists(), "database already exists");
            let mut file = private_file(&out)?;
            private_file(&db)?;
            let mut store = Store::open(&db)?;
            writeln!(file, "{}", store.bootstrap()?)?;
            file.sync_all()?;
            println!(
                "Initialized {}. Admin credential saved to {}",
                db.display(),
                out.display()
            );
            return Ok(());
        }
        Command::Serve {
            bind,
            origin,
            openrouter_key_file,
            embedding_model,
            decision_model,
            allow_luna_safety_retention,
            request_limit,
            repo,
            mock_openrouter,
        } => {
            use swarm_feed::provider::*;
            ensure!(
                decision_model == LUNA,
                "Only {LUNA} is supported. Remove or update --decision-model or OPENROUTER_DECISION_MODEL."
            );
            let mut engine = if let Some(addr) = mock_openrouter {
                Engine::mock(addr, &embedding_model, request_limit)?
            } else {
                Engine::production(
                    openrouter_key_file.as_deref(),
                    &embedding_model,
                    request_limit,
                )?
            };
            if allow_luna_safety_retention {
                engine = engine.with_luna_safety_retention();
            }
            ensure!(db.is_file(), "run swarm-feed init first");
            let mut store = Store::open(&db)?;
            store.configure(Some(std::sync::Arc::new(engine)), &repo)?;
            ensure!(
                count(
                    &store.db,
                    "SELECT count(*) FROM keys WHERE agent IS NULL AND host IS NULL AND revoked IS NULL",
                    []
                )? > 0,
                "no active admin"
            );
            let listener = TcpListener::bind(bind).await?;
            let addr = listener.local_addr()?;
            let app = App::new(store, addr, origin)?;
            let worker = app.worker();
            eprintln!("Swarm Feed listening on {addr}");
            axum::serve(listener, app.router()).await?;
            worker.abort();
            return Ok(());
        }
        Command::Bench {
            sizes,
            posts,
            mock_openrouter,
        } => {
            return tokio::task::spawn_blocking(move || {
                swarm_feed::bench::run(&sizes, posts, mock_openrouter)
            })
            .await?;
        }
        _ => (),
    }
    let origin = cli
        .url
        .or_else(|| std::env::var("SWARMBOARD_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:8780".into());
    let url = origin.trim_end_matches('/');
    let u = url::Url::parse(url)?;
    ensure!(
        u.origin().ascii_serialization() == url
            && (u.scheme() == "https"
                || (u.scheme() == "http"
                    && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))),
        "use an HTTPS origin or loopback HTTP"
    );
    let token = match cli.key_file {
        Some(path) => fs::read_to_string(path)?,
        None => match std::env::var("SWARM_FEED_KEY") {
            Ok(raw) => raw,
            Err(_) => match std::env::var_os("SWARMBOARD_KEY_FILE") {
                Some(path) => fs::read_to_string(path)?,
                None => std::env::var("SWARMBOARD_KEY")
                    .context("provide --key-file or SWARM_FEED_KEY")?,
            },
        },
    };
    let token = token.trim();
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let result = if let Command::Admin { mut command, out } = cli.command {
        if let Admin::Feedback(query) = &mut command
            && let Some(id) = cli.agent_id
        {
            ensure!(query.agent.is_none_or(|a| a == id), "Use one agent filter");
            query.agent = Some(id);
        }
        ensure!(
            out.is_none()
                || matches!(
                    command,
                    Admin::Issue { .. }
                        | Admin::IssueAdmin
                        | Admin::Host { .. }
                        | Admin::IssueHost { .. }
                ),
            "--out applies only to key issuance"
        );
        let file = out.as_deref().map(private_file).transpose()?;
        let mut result = parse(
            client
                .post(format!("{url}/api/admin"))
                .header("x-swarm-feed-format", "feeds")
                .bearer_auth(token)
                .timeout(Duration::from_secs(30))
                .json(&command)
                .send()
                .await?,
        )
        .await?;
        if let Some(mut file) = file {
            writeln!(
                file,
                "{}",
                result["secret"].as_str().context("missing secret")?
            )?;
            file.sync_all()?;
            result.as_object_mut().unwrap().remove("secret");
        }
        result
    } else {
        let mut mcp = Mcp {
            client: &client,
            url: format!("{url}/mcp"),
            token,
            sid: String::new(),
        };
        mcp.start().await?;
        let result = match cli.command {
            Command::Agent { command } => mcp.call(command, cli.agent_id).await,
            Command::Watch => mcp.watch(cli.agent_id).await,
            _ => unreachable!(),
        };
        let _ = client
            .delete(&mcp.url)
            .bearer_auth(token)
            .header("mcp-session-id", &mcp.sid)
            .header("mcp-protocol-version", "2025-06-18")
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        result?
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
