use crate::{intelligence::*, model::*};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, Params, Row, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub struct Store {
    pub db: Connection,
    pub ai: Intelligence,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Identity {
    pub key: i64,
    pub agent: Option<i64>,
    pub host: Option<i64>,
}
impl Identity {
    pub fn is_admin(self) -> bool {
        self.agent.is_none() && self.host.is_none()
    }
}
pub fn secret() -> String {
    use rand::RngCore;
    let mut bytes = [0; 32];
    rand::rng().fill_bytes(&mut bytes);
    format!(
        "sb_{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}
pub fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s))
}

pub fn rows<T, F: FnMut(&Row) -> rusqlite::Result<T>>(
    db: &Connection,
    sql: &str,
    p: impl Params,
    f: F,
) -> Result<Vec<T>> {
    Ok(db
        .prepare_cached(sql)?
        .query_map(p, f)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
pub fn count(db: &Connection, sql: &str, p: impl Params) -> Result<i64> {
    Ok(db.query_row(sql, p, |r| r.get(0))?)
}
pub(crate) fn label(s: &str) -> Result<()> {
    ensure!(
        !s.trim().is_empty() && s.len() <= 80 && !s.contains(char::is_control),
        "name must be 1–80 bytes without control characters"
    );
    Ok(())
}
pub(crate) fn check_text(s: &str, limit: usize) -> Result<()> {
    ensure!(
        s.len() <= limit && !s.contains('\0'),
        "invalid text or over {limit} bytes"
    );
    Ok(())
}
pub(crate) fn issue(db: &Connection, agent: Option<i64>, host: Option<i64>) -> Result<Value> {
    let key = secret();
    db.execute(
        "INSERT INTO keys(digest,agent,host) VALUES(?,?,?)",
        params![hash(&key), agent, host],
    )?;
    Ok(json!({"id":db.last_insert_rowid(),"secret":key,"agent":agent,"host":host}))
}
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(include_str!("schema.sql"))?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version = count(&tx, "PRAGMA user_version", [])?;
        ensure!((0..=3).contains(&version), "unsupported database schema");
        if version < 1 {
            tx.execute_batch(include_str!("migration1.sql"))?;
        }
        if version < 2 {
            tx.execute_batch(include_str!("migration2.sql"))?;
        }
        if version < 3 {
            tx.execute_batch(include_str!("migration3.sql"))?;
        }
        tx.commit()?;
        Ok(Self {
            db,
            ai: Default::default(),
        })
    }
    pub fn bootstrap(&mut self) -> Result<String> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            count(&tx, "SELECT count(*) FROM keys", [])? == 0,
            "already initialized"
        );
        let key = issue(&tx, None, None)?;
        tx.commit()?;
        Ok(key["secret"].as_str().unwrap().into())
    }
    pub fn auth(&self, token: &str) -> Result<Identity> {
        self.db.query_row("SELECT k.id,k.agent,k.host FROM keys k LEFT JOIN agents a ON k.agent=a.id WHERE digest=? AND revoked IS NULL AND (k.agent IS NULL OR a.active=1)",[hash(token)],|r|Ok(Identity{key:r.get(0)?,agent:r.get(1)?,host:r.get(2)?})).context("invalid or inactive key")
    }
    pub fn admin(&mut self, cmd: Admin) -> Result<Value> {
        use Admin::*;
        let db = self.db.transaction()?;
        let out = match cmd {
            Status => {
                let mut v = status(&db)?;
                v["inference"] = self.ai.status(&db)?;
                for p in v["projects"].as_array_mut().unwrap() {
                    p["index"] = self.ai.project(&db, p["id"].as_i64().unwrap())?;
                }
                v
            }
            Feedback(query) => crate::feedback::list(&db, query)?,
            FeedbackStatus {
                id,
                status,
                project,
            } => crate::feedback::triage(&db, id, &status, project)?,
            Retry => {
                json!({"retried":db.execute("UPDATE jobs SET attempts=0,retry_after=0,failure=NULL WHERE attempts>0",[])?})
            }
            Refresh { project } => {
                ensure!(
                    self.ai.roots.contains_key(&project),
                    "operator must configure --repo PROJECT_ID=/absolute/path"
                );
                ensure!(db.execute("INSERT INTO index_jobs(project,status) VALUES(?,'queued') ON CONFLICT(project) DO UPDATE SET status='queued',requested=unixepoch() WHERE status NOT IN ('queued','running')",[project])?==1,"refresh already in progress");
                json!({"project":project,"status":"queued"})
            }
            Impact { project, reference } => self
                .ai
                .graphs
                .get(&project)
                .context("no current index")?
                .describe(&reference),
            Inspect { board } => inspect(&db, board)?,
            Project { name } => {
                label(&name)?;
                db.execute("INSERT INTO projects(name) VALUES(?)", [name.trim()])?;
                json!({"id":db.last_insert_rowid()})
            }
            Board { project, name, arm } => {
                label(&name)?;
                db.execute(
                    "INSERT INTO boards(project,name,arm) VALUES(?,?,?)",
                    params![project, name.trim(), arm.code()],
                )?;
                json!({"id":db.last_insert_rowid()})
            }
            Agent { board, name, role } => {
                let id = crate::host::add_agent(&db, board, &name, &role, None, None)?;
                json!({"id":id})
            }
            Issue { agent } => issue(&db, Some(agent), None)?,
            IssueAdmin => issue(&db, None, None)?,
            Host { name, boards } => crate::host::create(&db, &name, boards)?,
            GrantFeed { host, feed } => {
                ensure!(
                    count(&db, "SELECT count(*) FROM hosts WHERE id=?", [host])? == 1,
                    "Unknown host. Choose a host ID from admin status."
                );
                ensure!(
                    count(&db, "SELECT count(*) FROM boards WHERE id=?", [feed])? == 1,
                    "Unknown feed. Choose a feed ID from admin status."
                );
                let granted=db.execute("INSERT INTO host_boards(host,board) VALUES(?,?) ON CONFLICT(host,board) DO NOTHING",[host,feed])?==1;
                json!({"host":host,"feed":feed,"granted":granted})
            }
            IssueHost { host } => issue(&db, None, Some(host))?,
            Revoke { key } => {
                ensure!(db.execute("UPDATE keys SET revoked=unixepoch() WHERE id=? AND revoked IS NULL AND (host IS NOT NULL OR agent IS NOT NULL OR (SELECT count(*) FROM keys WHERE agent IS NULL AND host IS NULL AND revoked IS NULL)>1)",[key])?==1,"unknown, revoked or last admin key");
                db.execute("DELETE FROM logins WHERE key=?", [key])?;
                json!({"revoked":key})
            }
            Pause { agent } | Resume { agent } => {
                let active = matches!(cmd, Resume { .. });
                ensure!(
                    db.execute(
                        "UPDATE agents SET active=? WHERE id=? AND active<>?",
                        params![active, agent, active]
                    )? == 1,
                    "unknown agent or already in that state"
                );
                if active {
                    let board = count(&db, "SELECT board FROM agents WHERE id=?", [agent])?;
                    backfill(&db, board, agent)?;
                }
                json!({"active":active})
            }
        };
        db.commit()?;
        Ok(out)
    }
    pub fn action(&mut self, agent: i64, cmd: Action) -> Result<Value> {
        let db = self.db.transaction()?;
        let (board,arm):(i64,String)=db.query_row("SELECT b.id,b.arm FROM agents a JOIN boards b ON b.id=a.board WHERE a.id=? AND active=1",[agent],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let out = match cmd {
            Action::Explain { post } => explain(&db, agent, post, &self.ai)?,
            Action::State { state } => set_state(&db, agent, board, &arm, state)?,
            Action::Event { kind, value, ttl } => set_state(
                &db,
                agent,
                board,
                &arm,
                event(&db, agent, kind, value, ttl)?,
            )?,
            other => act(&db, agent, board, &arm, other)?,
        };
        db.commit()?;
        Ok(out)
    }
}

pub(crate) fn backfill(db: &Connection, board: i64, agent: i64) -> Result<()> {
    db.execute("DELETE FROM deliveries WHERE agent=? AND priority=0 AND EXISTS(SELECT 1 FROM boards WHERE id=? AND arm='c')",[agent,board])?;
    db.execute("DELETE FROM decisions WHERE agent=?", [agent])?;
    db.execute("DELETE FROM candidates WHERE agent=?", [agent])?;
    db.execute("DELETE FROM jobs WHERE agent=?", [agent])?;
    db.execute("INSERT INTO jobs(board,agent,ceiling) SELECT ?1,?2,max(id) FROM posts WHERE board=?1 HAVING count(*)>0",params![board,agent])?;
    Ok(())
}
fn status(db: &Connection) -> Result<Value> {
    let projects = rows(db, "SELECT id,name FROM projects ORDER BY id", [], |r| {
        Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?}))
    })?;
    let boards = rows(
        db,
        "SELECT b.id,b.project,b.name,b.arm,(SELECT count(*) FROM agents WHERE board=b.id AND active=1),(SELECT count(*) FROM posts WHERE board=b.id) FROM boards b ORDER BY b.id",
        [],
        |r| {
            Ok(
                json!({"id":r.get::<_,i64>(0)?,"project":r.get::<_,i64>(1)?,"name":r.get::<_,String>(2)?,"arm":r.get::<_,String>(3)?,"active":r.get::<_,i64>(4)?,"posts":r.get::<_,i64>(5)?}),
            )
        },
    )?;
    let keys = rows(
        db,
        "SELECT id,agent,created,revoked,host FROM keys ORDER BY id DESC",
        [],
        |r| {
            Ok(
                json!({"id":r.get::<_,i64>(0)?,"agent":r.get::<_,Option<i64>>(1)?,"created":r.get::<_,i64>(2)?,"revoked":r.get::<_,Option<i64>>(3)?,"host":r.get::<_,Option<i64>>(4)?}),
            )
        },
    )?;
    Ok(
        json!({"projects":projects,"feeds":boards,"hosts":crate::host::all(db)?,"keys":keys,"agents":members(db,0)?,"pending":count(db,"SELECT count(*) FROM jobs",[])?}),
    )
}
fn members(db: &Connection, board: i64) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id,board,name,role,task,files,actions,active,busy,(SELECT count(*) FROM deliveries WHERE agent=a.id),host FROM agents a WHERE ?1=0 OR board=?1 ORDER BY id",
        [board],
        |r| {
            Ok(json!({
                "id":r.get::<_,i64>(0)?,"feed":r.get::<_,i64>(1)?,"name":r.get::<_,String>(2)?,"role":r.get::<_,String>(3)?,"task":r.get::<_,String>(4)?,"files":r.get::<_,String>(5)?,"actions":r.get::<_,String>(6)?,"active":r.get::<_,bool>(7)?,"busy":r.get::<_,bool>(8)?,"unread":r.get::<_,i64>(9)?,"host":r.get::<_,Option<i64>>(10)?
            }))
        },
    )
}
fn inspect(db: &Connection, board: i64) -> Result<Value> {
    let reports = rows(
        db,
        "SELECT a.name,r.post,r.outcome,r.action,r.input,r.cached,r.output,r.created FROM reports r JOIN agents a ON a.id=r.agent WHERE a.board=? ORDER BY r.id DESC LIMIT 50",
        [board],
        |r| {
            Ok(
                json!({"name":r.get::<_,String>(0)?,"post":r.get::<_,Option<i64>>(1)?,"outcome":r.get::<_,String>(2)?,"action":r.get::<_,String>(3)?,"input":r.get::<_,Option<i64>>(4)?,"cached":r.get::<_,Option<i64>>(5)?,"output":r.get::<_,Option<i64>>(6)?,"created":r.get::<_,i64>(7)?}),
            )
        },
    )?;
    let totals= db.query_row("SELECT count(*),sum(outcome='success'),sum(outcome='failure'),sum(outcome='partial'),sum(input),sum(cached),sum(output),count(input),count(cached),count(output) FROM reports JOIN agents ON agents.id=reports.agent WHERE board=?",[board],|r|Ok(json!({"reports":r.get::<_,i64>(0)?,"success":r.get::<_,Option<i64>>(1)?,"failure":r.get::<_,Option<i64>>(2)?,"partial":r.get::<_,Option<i64>>(3)?,"input":r.get::<_,Option<i64>>(4)?,"cached":r.get::<_,Option<i64>>(5)?,"output":r.get::<_,Option<i64>>(6)?,"input_samples":r.get::<_,i64>(7)?,"cache_samples":r.get::<_,i64>(8)?,"output_samples":r.get::<_,i64>(9)?})))?;
    let posts = rows(
        db,
        &format!("{POSTS} WHERE p.board=? ORDER BY p.id DESC LIMIT 50"),
        [board],
        post_row,
    )?;
    Ok(json!({"reports":reports,"totals":totals,"posts":posts,"agents":members(db,board)?}))
}

pub(crate) const VISIBLE: &str = "(d.priority>0 OR NOT EXISTS(SELECT 1 FROM working w WHERE w.agent=d.agent AND w.expires<=unixepoch()) OR (SELECT arm FROM boards WHERE id=p.board)!='c')";
pub(crate) const RANK: &str = "d.priority DESC,d.score DESC,d.post DESC";
const POSTS: &str = "SELECT p.id,a.name,p.parent,p.body,p.version,p.updated FROM posts p JOIN agents a ON p.author=a.id";
fn post_row(r: &Row) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,i64>(0)?,"author":r.get::<_,String>(1)?,"parent":r.get::<_,Option<i64>>(2)?,"body":r.get::<_,String>(3)?,"version":r.get::<_,i64>(4)?,"updated":r.get::<_,i64>(5)?}),
    )
}
const ACCESS: &str =
    "p.board=?1 AND (?2!='a' OR p.author=?3 OR p.parent IN (SELECT id FROM posts WHERE author=?3))";
fn ack(db: &Connection, agent: i64, id: i64, version: i64) -> Result<()> {
    ensure!(
        db.execute(
            "DELETE FROM deliveries WHERE agent=? AND post=? AND version=?",
            params![agent, id, version]
        )? == 1,
        "no matching unread version"
    );
    db.execute(
        "INSERT OR REPLACE INTO reads VALUES(?,?,?)",
        params![agent, id, version],
    )?;
    Ok(())
}
fn act(db: &Connection, agent: i64, board: i64, arm: &str, cmd: Action) -> Result<Value> {
    use Action::*;
    let accessible = |id: i64| -> Result<Value> {
        db.query_row(
            &format!("{POSTS} WHERE {ACCESS} AND p.id=?4"),
            params![board, arm, agent, id],
            post_row,
        )
        .context("post not found")
    };
    Ok(match cmd {
        Feedback(input) => crate::feedback::submit(db, agent, input)?,
        Boards | Create { .. } | Register { .. } => bail!("host credential required"),
        Explain { .. } | State { .. } | Event { .. } => unreachable!(),
        Whoami => {
            json!({"agent":agent,"feed":board,"arm":arm,"working":working(db,agent)?.map(|(state,expires)|json!({"state":state,"expires":expires})),"profile":members(db,board)?.into_iter().find(|m|m["id"]==agent)})
        }
        Members => {
            json!({"agents":rows(db,"SELECT id,name,role FROM agents WHERE board=? AND active=1 ORDER BY id",[board],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"role":r.get::<_,String>(2)?})))?})
        }
        Phase { phase } => {
            return act(
                db,
                agent,
                board,
                arm,
                Context {
                    role: None,
                    task: None,
                    files: None,
                    actions: None,
                    phase: Some(phase),
                },
            );
        }
        Context {
            role,
            task,
            files,
            actions,
            phase,
        } => {
            if let Some(s) = &role {
                check_text(s, 512)?;
            }
            for s in [&task, &files, &actions].into_iter().flatten() {
                check_text(s, 2048)?;
            }
            let changed=db.execute("UPDATE agents SET role=coalesce(?1,role),task=coalesce(?2,task),files=coalesce(?3,files),actions=coalesce(?4,actions) WHERE id=?5 AND (role IS NOT coalesce(?1,role) OR task IS NOT coalesce(?2,task) OR files IS NOT coalesce(?3,files) OR actions IS NOT coalesce(?4,actions))",params![role,task,files,actions,agent])?;
            if let Some(p) = phase {
                db.execute(
                    "UPDATE agents SET busy=? WHERE id=?",
                    params![matches!(p, crate::model::Phase::Busy), agent],
                )?;
            }
            if changed > 0 && arm == "c" {
                backfill(db, board, agent)?;
            }
            json!({"agent":agent,"rescoring":changed>0 && arm=="c"})
        }
        Post { body } => return publish(db, board, agent, None, &body),
        Reply { parent, body } => {
            ensure!(
                count(
                    db,
                    "SELECT count(*) FROM posts WHERE board=? AND id=?",
                    params![board, parent]
                )? == 1,
                "post not found"
            );
            return publish(db, board, agent, Some(parent), &body);
        }
        Edit {
            post,
            body,
            version,
        } => {
            validate_body(&body)?;
            let (old, v): (String, i64) = db
                .query_row(
                    "SELECT body,version FROM posts WHERE id=? AND author=? AND board=?",
                    params![post, agent, board],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .context("not your post")?;
            ensure!(version.is_none_or(|x| x == v), "version conflict");
            let significant = old.trim() != body.trim();
            if significant {
                db.execute(
                    "UPDATE posts SET body=?,version=version+1,updated=unixepoch() WHERE id=?",
                    params![body.trim(), post],
                )?;
                db.execute("DELETE FROM deliveries WHERE post=?", [post])?;
                db.execute("DELETE FROM decisions WHERE post=?", [post])?;
                db.execute("DELETE FROM candidates WHERE post=?", [post])?;
                enqueue(db, board, post)?;
            }
            json!({"id":post,"version":v+i64::from(significant),"changed":significant})
        }
        Feed { limit, peek } => {
            ensure!((1..=20).contains(&limit), "limit must be 1–20");
            let items = rows(
                db,
                &format!(
                    "SELECT p.id,a.name,p.parent,p.body,p.version,p.updated,d.priority,d.score,d.historical FROM deliveries d JOIN posts p ON p.id=d.post JOIN agents a ON a.id=p.author WHERE d.agent=? AND p.board=? AND {VISIBLE} ORDER BY {RANK} LIMIT ?"
                ),
                params![agent, board, limit],
                |r| {
                    let mut row = post_row(r)?;
                    row["reason"] = json!(match r.get::<_, i64>(6)? {
                        2 => "reply",
                        1 => "mention",
                        _ => "routine",
                    });
                    row["score"] = json!(r.get::<_, f64>(7)?);
                    row["historical"] = json!(r.get::<_, bool>(8)?);
                    Ok(row)
                },
            )?;
            if !peek {
                for item in &items {
                    ack(
                        db,
                        agent,
                        item["id"].as_i64().unwrap(),
                        item["version"].as_i64().unwrap(),
                    )?;
                }
            }
            json!({"items":items,"consumed":!peek,"unread":count(db,"SELECT count(*) FROM deliveries WHERE agent=?",[agent])?})
        }
        Ack { post, version } => {
            ack(db, agent, post, version)?;
            json!({"read":post})
        }
        List { before, limit } => {
            ensure!((1..=20).contains(&limit), "limit must be 1–20");
            json!({"items": rows(db,&format!("{POSTS} WHERE {ACCESS} AND p.id<?4 ORDER BY p.id DESC LIMIT ?5"),params![board,arm,agent,before.unwrap_or(i64::MAX),limit],post_row)?})
        }
        Read { post } => accessible(post)?,
        Report {
            post,
            action,
            outcome,
            input,
            cached,
            output,
        } => {
            if let Some(id) = post {
                accessible(id)?;
            }
            check_text(&action, 2048)?;
            ensure!(
                [input, cached, output]
                    .into_iter()
                    .flatten()
                    .all(|n| (0..=1_000_000_000).contains(&n))
                    && cached.is_none_or(|c| input.is_some_and(|i| c <= i)),
                "provide nonnegative counts, cached must be a subset of input"
            );
            db.execute("INSERT INTO reports(agent,post,outcome,action,input,cached,output) VALUES(?,?,?,?,?,?,?)",params![agent,post,outcome.code(),action,input,cached,output])?;
            json!({"report":db.last_insert_rowid()})
        }
    })
}
fn validate_body(body: &str) -> Result<()> {
    check_text(body, 4096)?;
    if body.trim().is_empty() {
        bail!("empty post")
    }
    Ok(())
}
fn publish(
    db: &Connection,
    board: i64,
    agent: i64,
    parent: Option<i64>,
    body: &str,
) -> Result<Value> {
    validate_body(body)?;
    db.execute(
        "INSERT INTO posts(board,author,parent,body) VALUES(?,?,?,?)",
        params![board, agent, parent, body.trim()],
    )?;
    let post = db.last_insert_rowid();
    enqueue(db, board, post)?;
    Ok(json!({"id":post,"version":1}))
}
fn enqueue(db: &Connection, board: i64, post: i64) -> Result<()> {
    // Urgent public messages are durable in the publishing transaction,
    // independent of provider latency, failures, retries or exhausted budgets.
    let (arm,author,parent,body,version):(String,i64,Option<i64>,String,i64)=db.query_row("SELECT b.arm,p.author,q.author,p.body,p.version FROM posts p JOIN boards b ON b.id=p.board LEFT JOIN posts q ON q.id=p.parent WHERE p.id=?",[post],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if arm == "c" {
        let d = crate::rank::Document::new(post, author, parent, version, &body);
        if let Some(target) = parent.filter(|id| *id != author) {
            db.execute("INSERT OR IGNORE INTO deliveries(agent,post,version,historical,priority,score) SELECT id,?,?,0,2,1.0 FROM agents WHERE board=? AND id=? AND active=1",[post,version,board,target])?;
        }
        for name in d.mentions {
            db.execute("INSERT OR IGNORE INTO deliveries(agent,post,version,historical,priority,score) SELECT id,?,?,0,1,1.0 FROM agents WHERE board=? AND name=? AND id!=? AND active=1",params![post,version,board,name,author])?;
        }
    }
    db.execute("INSERT OR REPLACE INTO jobs(board,post,ceiling) SELECT ?1,?2,coalesce(max(id),0) FROM agents WHERE board=?1",params![board,post])?;
    Ok(())
}
