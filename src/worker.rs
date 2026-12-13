use crate::{
    graph::Graph,
    intelligence::working,
    provider::{BATCH, Engine, Vector, cosine},
    rank::*,
    store::*,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

const PAGE: i64 = BATCH as i64;
pub const HISTORY: i64 = 12;
pub const ROUTINE: i64 = 40;
struct Batch {
    id: i64,
    board: i64,
    post: i64,
    agent: i64,
    ceiling: i64,
    epoch: i64,
    arm: String,
    n: usize,
    profiles: Vec<(Profile, i64)>,
    docs: Vec<Document>,
    scores: BTreeMap<(i64, i64), (f64, Value)>,
    engine: Option<Arc<Engine>>,
    graph: Arc<Graph>,
    vectors: BTreeMap<String, Vector>,
    missing: BTreeSet<String>,
    pairs: Vec<(usize, usize)>,
}
pub fn background_step(shared: &Mutex<Store>) -> Result<bool> {
    let Some(mut work) = shared.lock().unwrap().snapshot()? else {
        return Ok(false);
    };
    let result = work.score();
    shared.lock().unwrap().finish(work, result)?;
    Ok(true)
}
fn clip(s: &str, n: usize) -> String {
    s[..s.floor_char_boundary(n.min(s.len()))].into()
}
fn profile(db: &Connection, id: i64, name: String, base: [String; 4]) -> Result<Profile> {
    let state = working(db, id)?;
    let now = count(db, "SELECT unixepoch()", [])?;
    let mut context = json!({});
    let mut parts = vec![];
    if let Some((w, end)) = &state {
        for (k, v) in [
            ("goal", &w.goal),
            ("summary", &w.summary),
            ("blockers", &w.blockers),
            ("symbols", &w.symbols),
            ("touched", &w.touched),
            ("observations", &w.observations),
        ] {
            if !v.is_empty() {
                context[k] = json!(clip(v, 256));
                parts.push(v.clone());
            }
        }
        context["confidence"] = json!(w.confidence);
        context["remaining_ttl_fraction"] = json!((*end - now) as f64 / w.ttl as f64);
    }
    for (key, value) in ["role", "task", "files", "actions"].into_iter().zip(base) {
        if !value.is_empty() {
            context[key] = json!(clip(&value, 320));
            parts.push(value);
        }
    }
    let text = parts.join("\n");
    Ok(Profile {
        id,
        name,
        context,
        text,
        expires: state.map(|s| s.1),
    })
}
impl Batch {
    fn prepare(&mut self, db: &Connection) -> Result<()> {
        if self.arm != "c" {
            return Ok(());
        }
        let engine = self
            .engine
            .as_ref()
            .context("missing OpenRouter configuration")?;
        for (i, (agent, _)) in self.profiles.iter().enumerate() {
            for (j, post) in self.docs.iter().enumerate() {
                if post.author == agent.id
                    || count(
                        db,
                        "SELECT EXISTS(SELECT 1 FROM reads WHERE agent=? AND post=? AND version=?)",
                        params![agent.id, post.id, post.version],
                    )? != 0
                {
                    continue;
                }
                self.pairs.push((i, j));
                for text in [&agent.text, &post.body] {
                    if text.trim().is_empty()
                        || self.vectors.contains_key(text)
                        || self.missing.contains(text)
                    {
                        continue;
                    }
                    let data: Option<Vec<u8>> = db
                        .prepare_cached(
                            "SELECT vector FROM embeddings WHERE board=? AND model=? AND digest=?",
                        )?
                        .query_row(params![self.board, engine.cache_id, hash(text)], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    if let Some(bytes) = data {
                        self.vectors
                            .insert(text.clone(), postcard::from_bytes(&bytes)?);
                    } else {
                        self.missing.insert(text.clone());
                    }
                }
            }
        }
        Ok(())
    }
    fn score(&mut self) -> Result<()> {
        if self.pairs.is_empty() {
            return Ok(());
        }
        let engine = self.engine.as_ref().context("OpenRouter unavailable")?;
        let missing: Vec<_> = self.missing.iter().cloned().collect();
        let embeddings =
            engine.encode(&missing.iter().map(|t| clip(t, 4096)).collect::<Vec<_>>())?;
        self.vectors.extend(missing.into_iter().zip(embeddings));
        let mut cases = vec![];
        for &(i, j) in &self.pairs {
            let a = &self.profiles[i].0;
            let d = &self.docs[j];
            let message = &self.vectors[&d.body];
            let semantic = self
                .vectors
                .get(&a.text)
                .map(|v| cosine(v, message))
                .transpose()?;
            let anchors = self.graph.anchors(&a.text);
            let impact = self.graph.impact(&d.body);
            let distance = anchors.iter().filter_map(|f| impact.get(f)).min();
            let code = self
                .graph
                .vectors(&anchors)
                .map(|v| cosine(v, message))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .reduce(f64::max);
            let evidence = json!({"semantic_cosine":semantic,"file_cosine":code,"dependency_distance":distance,"impacted_files":impact.len(),"context_anchors":anchors.len(),"context_expires":a.expires,"confidence":a.context["confidence"],"freshness":a.context["remaining_ttl_fraction"],"feed_threshold":threshold(self.n),"notification_threshold":0.5});
            cases.push(json!({"post":clip(&d.body,2048),"context":a.context,"evidence":evidence}));
        }
        let (response_model, probabilities) = engine.decide_with_model(&cases)?;
        for ((&(i, j), score), mut case) in self.pairs.iter().zip(probabilities).zip(cases) {
            case["evidence"]["decision_response_model"] = json!(response_model);
            case["evidence"]["decision_provider"] = engine.decision_provider();
            self.scores.insert(
                (self.profiles[i].0.id, self.docs[j].id),
                (score, case["evidence"].clone()),
            );
        }
        Ok(())
    }
}
impl Store {
    pub fn step(&mut self) -> Result<bool> {
        let Some(mut work) = self.snapshot()? else {
            return Ok(false);
        };
        let result = work.score();
        self.finish(work, result)?;
        Ok(true)
    }
    fn finish(&mut self, work: Batch, result: Result<()>) -> Result<()> {
        self.expire()?;
        if let Some(engine) = &work.engine {
            let db = self.db.transaction()?;
            for text in &work.missing {
                if let Some(vector) = work.vectors.get(text) {
                    db.execute("INSERT OR IGNORE INTO embeddings(board,model,digest,vector) VALUES(?,?,?,?)",params![work.board,engine.cache_id,hash(text),postcard::to_allocvec(vector)?])?;
                }
            }
            if !work.missing.is_empty() {
                db.execute("DELETE FROM embeddings WHERE board=?1 AND id<=(SELECT id FROM embeddings WHERE board=?1 ORDER BY id DESC LIMIT 1 OFFSET 8192)",[work.board])?;
            }
            db.commit()?;
        }
        if let Err(e) = result {
            self.db.execute("UPDATE jobs SET attempts=attempts+1,retry_after=unixepoch()+CASE attempts WHEN 0 THEN 2 ELSE 10 END,failure=? WHERE id=?",params![e.to_string(),work.id])?;
            return Err(e);
        }
        self.commit_batch(work)
    }
    fn snapshot(&mut self) -> Result<Option<Batch>> {
        self.expire()?;
        let db = &self.db;
        let Some((id,board,post,agent,cursor,ceiling,arm,epoch,project))=db.query_row(
            "SELECT j.id,j.board,j.post,j.agent,j.cursor,j.ceiling,b.arm,b.epoch,b.project FROM jobs j JOIN boards b ON b.id=j.board WHERE j.attempts<3 AND j.retry_after<=unixepoch() ORDER BY j.id LIMIT 1",[],
            |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,String>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?))).optional()? else{return Ok(None)};
        let n = count(
            db,
            "SELECT count(*) FROM agents WHERE board=? AND active=1",
            [board],
        )? as usize;
        let mut profiles = vec![];
        for (a, name, base, joined) in rows(
            db,
            "SELECT id,name,role,task,files,actions,joined FROM agents WHERE board=?1 AND active=1 AND ((?2=0 AND id<=?3 AND id>?4) OR id=?2) ORDER BY id LIMIT ?5",
            params![board, agent, ceiling, cursor, PAGE],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                    r.get(6)?,
                ))
            },
        )? {
            profiles.push((profile(db, a, name, base)?, joined));
        }
        let base = "SELECT p.id,p.author,q.author,p.version,p.body FROM posts p LEFT JOIN posts q ON p.parent=q.id WHERE p.board=?";
        let sql = if post == 0 {
            format!("{base} AND p.id>? AND p.id<=? ORDER BY p.id LIMIT {PAGE}")
        } else {
            format!("{base} AND p.id=? AND ?=0")
        };
        let docs = rows(
            db,
            &sql,
            if post == 0 {
                [board, cursor, ceiling]
            } else {
                [board, post, 0]
            },
            |r| {
                Ok(Document::new(
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    &r.get::<_, String>(4)?,
                ))
            },
        )?;
        let mut batch = Batch {
            id,
            board,
            post,
            agent,
            ceiling,
            epoch,
            arm,
            n,
            profiles,
            docs,
            scores: Default::default(),
            engine: self.ai.engine.clone(),
            graph: self.ai.graphs.get(&project).cloned().unwrap_or_default(),
            missing: Default::default(),
            vectors: Default::default(),
            pairs: vec![],
        };
        batch.prepare(db)?;
        Ok(Some(batch))
    }

    fn commit_batch(&mut self, work: Batch) -> Result<()> {
        let Batch {
            id,
            board,
            post,
            agent,
            ceiling,
            epoch,
            arm,
            n,
            profiles,
            docs,
            scores,
            ..
        } = work;
        let db = self.db.transaction()?;
        // A replaced job, profile change, or edit invalidates the snapshot.
        if db.execute("DELETE FROM jobs WHERE id=?1 AND EXISTS(SELECT 1 FROM boards WHERE id=?2 AND epoch=?3)",[id,board,epoch])?==0 {return Ok(())}
        if post != 0 && profiles.len() == BATCH && profiles.last().unwrap().0.id < ceiling {
            db.execute(
                "INSERT INTO jobs(board,post,cursor,ceiling) VALUES(?,?,?,?)",
                [board, post, profiles.last().unwrap().0.id, ceiling],
            )?;
        }

        for (profile, joined) in profiles {
            for d in &docs {
                let historical = post == 0 && d.id <= joined;
                let priority = d.priority(&profile);
                let decision = scores.get(&(profile.id, d.id));
                let score = decision.map_or(0., |x| x.0);
                let selected = match arm.as_str() {
                    "a" => d.author != profile.id && priority == 2,
                    "b" => d.author != profile.id,
                    _ => {
                        d.author != profile.id
                            && (priority > 0 || (decision.is_some() && score >= threshold(n)))
                    }
                };
                if let Some((p, evidence)) = decision {
                    db.execute("INSERT OR REPLACE INTO decisions(agent,post,version,evidence,probability,selected) VALUES(?,?,?,?,?,?)",params![profile.id,d.id,d.version,evidence.to_string(),p,selected])?;
                }
                if historical {
                    if selected {
                        db.prepare_cached("INSERT OR REPLACE INTO candidates VALUES(?,?,?,?,?)")?
                            .execute(params![profile.id, d.id, d.version, priority, score])?;
                    }
                } else if selected {
                    db.prepare_cached("INSERT INTO deliveries(agent,post,version,historical,priority,score)
                        SELECT ?1,?2,?3,0,?4,?5 WHERE NOT EXISTS(SELECT 1 FROM reads WHERE agent=?1 AND post=?2 AND version=?3)
                        ON CONFLICT(agent,post) DO UPDATE SET score=excluded.score,priority=excluded.priority")?
                        .execute(params![profile.id,d.id,d.version,priority,score])?;
                } else if post == 0 {
                    db.prepare_cached("DELETE FROM deliveries WHERE agent=? AND post=?")?
                        .execute([profile.id, d.id])?;
                }
            }
            if post == 0 {
                db.execute("DELETE FROM candidates WHERE agent=?1 AND post NOT IN (SELECT post FROM candidates WHERE agent=?1 ORDER BY priority DESC,score DESC,post DESC LIMIT ?2)",[agent,HISTORY])?;
                if docs.len() == PAGE as usize && docs.last().unwrap().id < ceiling {
                    db.execute(
                        "INSERT INTO jobs(board,agent,cursor,ceiling) VALUES(?,?,?,?)",
                        [board, agent, docs.last().unwrap().id, ceiling],
                    )?;
                } else {
                    db.execute("DELETE FROM deliveries WHERE agent=?1 AND historical=1 AND post NOT IN (SELECT post FROM candidates WHERE agent=?1)",[agent])?;
                    db.execute("INSERT INTO deliveries(agent,post,version,historical,priority,score)
                        SELECT agent,post,version,1,priority,score FROM candidates c WHERE agent=?1 AND NOT EXISTS(SELECT 1 FROM reads r WHERE r.agent=c.agent AND r.post=c.post AND r.version=c.version)
                        ON CONFLICT(agent,post) DO UPDATE SET score=excluded.score, priority=excluded.priority",[agent])?;
                    db.execute("DELETE FROM candidates WHERE agent=?", [agent])?;
                }
            }
            if arm == "c" {
                db.prepare_cached("DELETE FROM deliveries WHERE id IN (SELECT id FROM deliveries WHERE agent=? AND priority=0 ORDER BY score DESC,post DESC LIMIT -1 OFFSET ?)")?.execute([profile.id,ROUTINE])?;
            }
        }
        db.commit()?;
        Ok(())
    }
}
