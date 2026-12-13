use crate::{
    graph::{self, Graph},
    model::*,
    provider::{Engine, LUNA},
    store::*,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct Intelligence {
    pub engine: Option<Arc<Engine>>,
    pub graphs: BTreeMap<i64, Arc<Graph>>,
    pub roots: BTreeMap<i64, Arc<File>>,
}
impl Intelligence {
    pub fn status(&self, db: &Connection) -> Result<Value> {
        let mut v = self
            .engine
            .as_ref()
            .map(|e| e.status())
            .unwrap_or(json!({"mode":"unconfigured"}));
        v["cached_texts"] = json!(count(db, "SELECT count(*) FROM embeddings", [])?);
        v["blocked_jobs"] = json!(count(
            db,
            "SELECT count(*) FROM jobs WHERE attempts>=3",
            []
        )?);
        v["last_failure"] = json!(
            db.query_row(
                "SELECT failure FROM jobs WHERE failure IS NOT NULL ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0)
            )
            .optional()?
        );
        Ok(v)
    }
    pub fn project(&self, db: &Connection, project: i64) -> Result<Value> {
        let mut v = self
            .graphs
            .get(&project)
            .map(|g| g.stats())
            .unwrap_or_else(|| json!({"files":0,"symbols":0,"edges":0}));
        v["configured"] = json!(self.roots.contains_key(&project));
        v["status"] = json!(
            db.query_row(
                "SELECT status FROM index_jobs WHERE project=?",
                [project],
                |r| r.get::<_, String>(0)
            )
            .optional()?
            .unwrap_or_else(|| "unindexed".into())
        );
        v["updated"] = json!(
            db.query_row(
                "SELECT updated FROM project_graph WHERE project=?",
                [project],
                |r| r.get::<_, i64>(0)
            )
            .optional()?
        );
        Ok(v)
    }
}
impl Store {
    pub fn configure(&mut self, engine: Option<Arc<Engine>>, repos: &[String]) -> Result<()> {
        let mut ai = Intelligence {
            engine,
            ..Default::default()
        };
        let tx = self.db.transaction()?;
        for spec in repos {
            ensure!(ai.engine.is_some(), "indexing requires trained mode");
            let (id, path) = spec
                .split_once('=')
                .context("use --repo PROJECT_ID=/absolute/path")?;
            let project = id.parse::<i64>()?;
            ensure!(
                project > 0 && !ai.roots.contains_key(&project),
                "invalid or duplicate project"
            );
            ai.roots
                .insert(project, Arc::new(graph::root(Path::new(path))?));
        }
        let policy = ai
            .engine
            .as_ref()
            .context("missing OpenRouter configuration")?
            .id
            .as_str();
        if let Some(e) = &ai.engine {
            let mut query = tx.prepare("SELECT project,model,snapshot FROM project_graph")?;
            let mut data = query.query([])?;
            while let Some(row) = data.next()? {
                if row.get::<_, String>(1)? != e.cache_id {
                    continue;
                }
                let graph: Graph = postcard::from_bytes(row.get_ref(2)?.as_blob()?)?;
                ai.graphs.insert(row.get(0)?, Arc::new(graph));
            }
        }
        tx.execute("UPDATE index_jobs SET status='refresh required' WHERE project IN (SELECT project FROM project_graph WHERE model!=?)",[&ai.engine.as_ref().unwrap().cache_id])?;
        tx.execute(
            "UPDATE index_jobs SET status='interrupted'  WHERE status IN ('queued','running')",
            [],
        )?;
        if count(&tx, "SELECT count(*) FROM policy WHERE version=?", [policy])? == 0 {
            tx.execute("INSERT OR REPLACE INTO policy VALUES(1,?)", [policy])?;
            // Replace old policy work atomically, including paused recipients.
            // Urgent rows retain their IDs and revert to the deterministic score
            // used on publish. Only active recipients start a new backfill now.
            tx.execute_batch(
                "DELETE FROM decisions;
                 DELETE FROM jobs WHERE board IN (SELECT id FROM boards WHERE arm='c');
                 DELETE FROM candidates WHERE agent IN
                    (SELECT a.id FROM agents a JOIN boards b ON b.id=a.board WHERE b.arm='c');
                 DELETE FROM deliveries WHERE priority=0 AND agent IN
                    (SELECT a.id FROM agents a JOIN boards b ON b.id=a.board WHERE b.arm='c');
                 UPDATE deliveries SET score=1.0 WHERE priority>0 AND agent IN
                    (SELECT a.id FROM agents a JOIN boards b ON b.id=a.board WHERE b.arm='c');",
            )?;
            rescore(&tx, None)?;
        }
        tx.commit()?;
        self.ai = ai;
        Ok(())
    }
    pub fn expire(&mut self) -> Result<()> {
        let expired = rows(
            &self.db,
            "SELECT w.agent,a.board,b.arm FROM working w JOIN agents a ON a.id=w.agent JOIN boards b ON b.id=a.board WHERE w.expires<=unixepoch() LIMIT 64",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)),
        )?;
        if !expired.is_empty() {
            let db = self.db.transaction()?;
            for (agent, board, arm) in expired {
                db.execute("DELETE FROM working WHERE agent=?", [agent])?;
                invalidate(&db, agent, board, &arm)?;
            }
            db.commit()?;
        }
        Ok(())
    }
}
fn rescore(db: &Connection, project: Option<i64>) -> Result<()> {
    db.execute(
        "UPDATE boards SET epoch=epoch+1 WHERE arm='c' AND (?1 IS NULL OR project=?1)",
        [project],
    )?;
    for (a, b) in rows(
        db,
        "SELECT a.id,b.id FROM agents a JOIN boards b ON a.board=b.id WHERE b.arm='c' AND active=1 AND (?1 IS NULL OR project=?1)",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )? {
        backfill(db, b, a)?;
    }
    Ok(())
}
pub fn index_step(shared: &Mutex<Store>) -> Result<bool> {
    let (project, root, prev, engine) = {
        let store = shared.lock().unwrap();
        let db = &store.db;
        let Some(id) = db
            .query_row(
                "SELECT project FROM index_jobs WHERE status='queued' ORDER BY requested LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let root = store
            .ai
            .roots
            .get(&id)
            .context("no operator mapping")?
            .clone();
        db.execute(
            "UPDATE index_jobs SET status='running' WHERE project=?",
            [id],
        )?;
        (
            id,
            root,
            store.ai.graphs.get(&id).cloned().unwrap_or_default(),
            store.ai.engine.clone().unwrap(),
        )
    };
    let result = (|| -> Result<()> {
        let graph = Graph::build(&root, &prev, &engine)?;
        // A loaded snapshot has a nonempty version. An identical refresh
        // must preserve delivery IDs, decisions, and per-session cursors.
        let changed = prev.version != graph.version
            || graph.reused != graph.files.len()
            || graph.removed != 0;
        let bytes = postcard::to_allocvec(&graph)?;
        let mut store = shared.lock().unwrap();
        let db = store.db.transaction()?;
        db.execute(
            "INSERT OR REPLACE INTO project_graph(project,model,snapshot) VALUES(?,?,?)",
            params![project, engine.cache_id, bytes],
        )?;
        db.execute(
            "UPDATE index_jobs SET status='ready' WHERE project=?",
            [project],
        )?;
        if changed {
            rescore(&db, Some(project))?;
        }
        db.commit()?;
        store.ai.graphs.insert(project, Arc::new(graph));
        Ok(())
    })();
    if let Err(e) = result {
        shared.lock().unwrap().db.execute(
            "UPDATE index_jobs SET status='failed' WHERE project=?",
            [project],
        )?;
        return Err(e);
    }
    Ok(true)
}
pub fn working(db: &Connection, agent: i64) -> Result<Option<(Working, i64)>> {
    Ok(db.query_row("SELECT goal,summary,blockers,symbols,touched,observations,confidence,expires-updated,expires FROM working WHERE agent=? AND expires>unixepoch()",[agent],|r|Ok((Working{goal:r.get(0)?,summary:r.get(1)?,blockers:r.get(2)?,symbols:r.get(3)?,touched:r.get(4)?,observations:r.get(5)?,confidence:r.get(6)?,ttl:r.get(7)?},r.get(8)?))).optional()?)
}
fn invalidate(db: &Connection, a: i64, b: i64, arm: &str) -> Result<()> {
    db.execute("UPDATE boards SET epoch=epoch+1 WHERE id=?", [b])?;
    if arm == "c" {
        backfill(db, b, a)?;
    }
    Ok(())
}
pub fn set_state(db: &Connection, a: i64, b: i64, arm: &str, w: Working) -> Result<Value> {
    for s in [
        &w.goal,
        &w.summary,
        &w.blockers,
        &w.symbols,
        &w.touched,
        &w.observations,
    ] {
        ensure!(
            s.len() <= 1024 && !s.contains('\0'),
            "state fields must be at most 1024 bytes"
        );
    }
    ensure!(
        (1..=86400).contains(&w.ttl) && (0.0..=1.0).contains(&w.confidence),
        "TTL 1–86400 seconds, confidence 0–1"
    );
    db.execute(
        "INSERT OR REPLACE INTO working VALUES(?,?,?,?,?,?,?,?,unixepoch(),unixepoch()+?)",
        params![
            a,
            w.goal,
            w.summary,
            w.blockers,
            w.symbols,
            w.touched,
            w.observations,
            w.confidence,
            w.ttl
        ],
    )?;
    invalidate(db, a, b, arm)?;
    Ok(
        json!({"agent":a,"expires":count(db,"SELECT expires FROM working WHERE agent=?",[a])?,"rescoring":arm=="c"}),
    )
}
pub fn event(
    db: &Connection,
    a: i64,
    kind: EventKind,
    value: String,
    ttl: Option<i64>,
) -> Result<Working> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 512 && !value.contains(['\n', '\r', '\0']),
        "event requires one line of up to 512 bytes"
    );
    let mut w = working(db, a)?.map(|v| v.0).unwrap_or_default();
    if let Some(t) = ttl {
        w.ttl = t;
    }
    let slot = match kind {
        EventKind::Open | EventKind::Edit => &mut w.touched,
        EventKind::Symbol => &mut w.symbols,
        EventKind::Observation => &mut w.observations,
        EventKind::Blocker => &mut w.blockers,
        EventKind::Goal => {
            w = Working {
                goal: value,
                ttl: w.ttl,
                ..Default::default()
            };
            return Ok(w);
        }
    };
    let mut updated = value;
    for line in slot.lines().take(7) {
        if updated.len() + line.len() < 1024 && !updated.lines().any(|l| l == line) {
            updated.push('\n');
            updated.push_str(line);
        }
    }
    *slot = updated;
    Ok(w)
}
pub fn explain(db: &Connection, a: i64, post: i64, ai: &Intelligence) -> Result<Value> {
    let engine = ai.engine.as_ref().context("requires OpenRouter")?;
    let (data,prob,chosen,version,priority):(String,f64,bool,i64,Option<i64>)=db.query_row("SELECT x.evidence,x.probability,x.selected,x.version,d.priority FROM decisions x LEFT JOIN deliveries d ON d.agent=x.agent AND d.post=x.post WHERE x.agent=? AND x.post=?",params![a,post],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).context("no current decision for this agent")?;
    Ok(
        json!({"evidence":serde_json::from_str::<Value>(&data)?,"probability":prob,"selected_by_filter":chosen,"version":version,"unread":priority.is_some(),"decision_model":LUNA,"embedding_model":engine.embedding,"mock":engine.mock,"routine_eligible_now":priority==Some(0) && eligible(db,a,post)?}),
    )
}
pub fn eligible(db: &Connection, a: i64, post: i64) -> Result<bool> {
    Ok(count(
        db,
        "SELECT count(*) FROM decisions d JOIN posts p ON p.id=d.post AND p.version=d.version JOIN agents a ON a.id=d.agent LEFT JOIN working w ON w.agent=a.id WHERE a.id=? AND d.post=? AND a.active=1 AND a.busy=0 AND d.probability>=0.5 AND (w.expires IS NULL OR w.expires>unixepoch())",
        [a, post],
    )? == 1)
}
