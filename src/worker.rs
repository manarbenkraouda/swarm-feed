use crate::{rank::*, store::*};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use std::sync::{Arc, Mutex};

const PAGE: i64 = 32;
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
    scores: Vec<f64>,
    classifier: Arc<dyn Classifier>,
}

pub fn background_step(shared: &Mutex<Store>) -> Result<bool> {
    let Some(mut work) = shared.lock().unwrap().snapshot()? else {
        return Ok(false);
    };
    work.score();
    shared.lock().unwrap().commit_batch(work)?;
    Ok(true)
}
impl Batch {
    fn score(&mut self) {
        for (profile, _) in &self.profiles {
            for d in &self.docs {
                self.scores.push(if self.arm == "c" {
                    self.classifier.relevance(profile, d)
                } else {
                    0.
                });
            }
        }
    }
}
impl Store {
    pub fn step(&mut self) -> Result<bool> {
        let Some(mut work) = self.snapshot()? else {
            return Ok(false);
        };
        work.score();
        self.commit_batch(work)?;
        Ok(true)
    }
    fn snapshot(&self) -> Result<Option<Batch>> {
        let db = &self.db;
        let Some((id,board,post,agent,cursor,ceiling,arm,epoch))=db.query_row(
            "SELECT j.id,j.board,j.post,j.agent,j.cursor,j.ceiling,b.arm,b.epoch FROM jobs j JOIN boards b ON b.id=j.board ORDER BY j.id LIMIT 1",[],
            |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,String>(6)?,r.get::<_,i64>(7)?))).optional()? else{return Ok(None)};

        let n = count(
            db,
            "SELECT count(*) FROM agents WHERE board=? AND active=1",
            [board],
        )? as usize;
        let profiles = rows(
            db,
            "SELECT id,name,role,task,files,actions,joined FROM agents WHERE board=?1 AND active=1 AND ((?2=0 AND id<=?3 AND id>?4) OR id=?2) ORDER BY id LIMIT 64",
            params![board, agent, ceiling, cursor],
            |r| {
                Ok((
                    Profile::new(
                        r.get(0)?,
                        r.get(1)?,
                        [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                    ),
                    r.get::<_, i64>(6)?,
                ))
            },
        )?;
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
        Ok(Some(Batch {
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
            scores: vec![],
            classifier: self.classifier.clone(),
        }))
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
        if post != 0 && profiles.len() == 64 && profiles.last().unwrap().0.id < ceiling {
            db.execute(
                "INSERT INTO jobs(board,post,cursor,ceiling) VALUES(?,?,?,?)",
                [board, post, profiles.last().unwrap().0.id, ceiling],
            )?;
        }
        let mut scores = scores.into_iter();
        for (profile, joined) in profiles {
            for d in &docs {
                let historical = post == 0 && d.id <= joined;
                let priority = d.priority(&profile);
                let score = scores.next().unwrap();
                let selected = match arm.as_str() {
                    "a" => d.author != profile.id && priority == 2,
                    "b" => d.author != profile.id,
                    _ => {
                        d.author != profile.id
                            && (priority > 0 || historical || keep(score, n, profile.id, d.id))
                    }
                };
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
