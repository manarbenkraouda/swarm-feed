//! Private, operator-reviewed reports about Swarm Feed itself.
//! No post, prompt, context, notification or inference job is attached.
use crate::store::{hash, rows};
use anyhow::{Result, ensure};
use clap::Args;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::LazyLock;

pub const CATEGORIES: [&str; 8] = [
    "bug",
    "routing",
    "relevance",
    "notifications",
    "performance",
    "usability",
    "suggestion",
    "other",
];
pub const SEVERITIES: [&str; 4] = ["low", "normal", "high", "critical"];

#[derive(Debug, Args, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    /// Short, sanitized description of a Swarm Feed problem.
    pub message: String,
    #[arg(long,value_parser=CATEGORIES)]
    pub category: Option<String>,
    #[arg(long,value_parser=SEVERITIES)]
    pub severity: Option<String>,
    #[arg(long)]
    pub impact: Option<String>,
    #[arg(long)]
    pub expected: Option<String>,
    #[arg(long)]
    pub observed: Option<String>,
    #[arg(long)]
    pub repro: Option<String>,
    #[arg(long)]
    pub suggestion: Option<String>,
    /// Reuse this opaque identifier only for retries of the same submission.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Query {
    #[arg(long)]
    pub project: Option<i64>,
    #[arg(long)]
    pub feed: Option<i64>,
    #[arg(long)]
    #[serde(alias = "agent_id")]
    pub agent: Option<i64>,
    #[arg(long,default_value="new",value_parser=["new","reviewed","resolved","all"])]
    pub status: String,
    #[arg(long,value_parser=CATEGORIES)]
    pub category: Option<String>,
    #[arg(long,value_parser=SEVERITIES)]
    pub severity: Option<String>,
    #[arg(long, default_value_t = 0)]
    pub after: i64,
    #[arg(long, default_value_t = 50)]
    pub limit: i64,
}
impl Default for Query {
    fn default() -> Self {
        Self {
            project: None,
            feed: None,
            agent: None,
            status: "new".into(),
            category: None,
            severity: None,
            after: 0,
            limit: 50,
        }
    }
}
static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)\bbearer\s+\S+|(?:secret|token|password|passwd|api[_-]?key|private[_-]?key)["']?\s*[:=]\s*\S+|<think>|\b(?:chain[_ -]of[_ -]thought|hidden reasoning|system prompt|raw context)\s*[:=]"#
).unwrap()
});

fn validate_text(value: &str, bytes: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty()
            && value.len() <= bytes
            && !value
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
        "Feedback text must be nonempty and at most {bytes} UTF-8 bytes. Remove control characters."
    );
    ensure!(
        !crate::graph::SECRET.is_match(value) && !SENSITIVE.is_match(value),
        "Remove credentials and private model context before submitting feedback."
    );
    Ok(())
}
fn labels(category: Option<&str>, severity: Option<&str>) -> Result<()> {
    ensure!(
        category.is_none_or(|v| CATEGORIES.contains(&v)),
        "Use a supported category or omit it."
    );
    ensure!(
        severity.is_none_or(|v| SEVERITIES.contains(&v)),
        "Use low, normal, high or critical severity."
    );
    Ok(())
}
pub(crate) fn submit(db: &Connection, agent: i64, input: Submission) -> Result<Value> {
    validate_text(&input.message, 1000)?;
    for v in [
        &input.impact,
        &input.expected,
        &input.observed,
        &input.repro,
        &input.suggestion,
    ]
    .into_iter()
    .flatten()
    {
        validate_text(v, 512)?;
    }
    let category = input.category.as_deref().unwrap_or("other");
    let severity = input.severity.as_deref().unwrap_or("normal");
    labels(Some(category), Some(severity))?;
    if let Some(key) = &input.idempotency_key {
        validate_text(key, 128)?;
        ensure!(
            key.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b)),
            "Use a stable nonsecret idempotency_key with letters, digits or -_.:/"
        );
    }
    let retry = input.idempotency_key.as_deref().map(hash);
    let digest = hash(&serde_json::to_string(&(
        input.message.trim(),
        category,
        severity,
        &input.impact,
        &input.expected,
        &input.observed,
        &input.repro,
        &input.suggestion,
    ))?);
    // Lookup and insertion share the action transaction and store lock.
    // Avoid allocating SQLite sequence numbers on successful retries.
    if let Some(key) = &retry
        && let Some((id, prior)) = db
            .query_row(
                "SELECT id,payload_digest FROM feedback WHERE agent=? AND retry_digest=?",
                params![agent, key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
    {
        ensure!(
            prior == digest,
            "This idempotency_key was used for different feedback. Use a new key for a new issue."
        );
        return Ok(json!({"id":id,"created":false}));
    }
    let id=db.query_row(
        "INSERT INTO feedback(project,feed,agent,category,severity,message,impact,expected,observed,repro,suggestion,retry_digest,payload_digest)
         SELECT b.project,b.id,a.id,?,?,?,?,?,?,?,?,?,? FROM agents a JOIN boards b ON b.id=a.board WHERE a.id=? AND a.active=1
         RETURNING id",
        params![category,severity,input.message.trim(),input.impact,input.expected,input.observed,input.repro,input.suggestion,retry,digest,agent],
        |r|r.get::<_,i64>(0))?;
    Ok(json!({"id":id,"created":true}))
}
pub(crate) fn list(db: &Connection, q: Query) -> Result<Value> {
    ensure!(
        matches!(q.status.as_str(), "new" | "reviewed" | "resolved" | "all"),
        "Use status new, reviewed, resolved or all."
    );
    ensure!(
        q.after >= 0 && (1..=100).contains(&q.limit),
        "Use a nonnegative after ID and limit 1–100."
    );
    ensure!(
        [q.project, q.feed, q.agent]
            .into_iter()
            .flatten()
            .all(|n| n > 0),
        "Filter IDs must be positive."
    );
    labels(q.category.as_deref(), q.severity.as_deref())?;
    let mut items=rows(db,
        "SELECT f.id,f.project,f.feed,f.agent,a.name,f.created,f.updated,f.status,f.category,f.severity,
            f.message,f.impact,f.expected,f.observed,f.repro,f.suggestion
         FROM feedback f JOIN agents a ON a.id=f.agent AND a.board=f.feed
         JOIN boards b ON b.id=f.feed AND b.project=f.project
         WHERE f.id>?1 AND (?2='all' OR f.status=?2)
            AND (?3 IS NULL OR f.project=?3) AND (?4 IS NULL OR f.feed=?4)
            AND (?5 IS NULL OR f.agent=?5) AND (?6 IS NULL OR f.category=?6)
            AND (?7 IS NULL OR f.severity=?7)
         ORDER BY f.id ASC LIMIT ?8",
        params![q.after,q.status,q.project,q.feed,q.agent,q.category,q.severity,q.limit+1], |r|{
            Ok(json!({
                "id":r.get::<_,i64>(0)?,"project":r.get::<_,i64>(1)?,"feed":r.get::<_,i64>(2)?,
                "agent_id":r.get::<_,i64>(3)?,"name":r.get::<_,String>(4)?,
                "created":r.get::<_,i64>(5)?,"updated":r.get::<_,i64>(6)?,"status":r.get::<_,String>(7)?,
                "category":r.get::<_,String>(8)?,"severity":r.get::<_,String>(9)?,"message":r.get::<_,String>(10)?,
                "impact":r.get::<_,Option<String>>(11)?,"expected":r.get::<_,Option<String>>(12)?,
                "observed":r.get::<_,Option<String>>(13)?,"repro":r.get::<_,Option<String>>(14)?,"suggestion":r.get::<_,Option<String>>(15)?
            }))
        })?;
    let has_more = items.len() > q.limit as usize;
    items.truncate(q.limit as usize);
    let next = has_more.then(|| items.last().unwrap()["id"].clone());
    Ok(json!({"items":items,"has_more":has_more,"next_after":next}))
}
pub(crate) fn triage(
    db: &Connection,
    id: i64,
    status: &str,
    project: Option<i64>,
) -> Result<Value> {
    ensure!(
        matches!(status, "new" | "reviewed" | "resolved"),
        "Use status new, reviewed or resolved."
    );
    let updated=db.query_row(
        "UPDATE feedback SET updated=CASE WHEN status=?1 THEN updated ELSE unixepoch() END,status=?1
         WHERE id=?2 AND (?3 IS NULL OR project=?3) RETURNING updated",
        params![status,id,project],|r|r.get::<_,i64>(0)).optional()?;
    ensure!(
        updated.is_some(),
        "Feedback ID unavailable. Check the ID and project filter."
    );
    Ok(json!({"id":id,"status":status,"updated":updated}))
}
