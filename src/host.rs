//! A host is the security boundary. Its agents are independent identities, not
//! separate security principals. No session stores a currently selected agent.
use crate::{
    model::{Action, Arm},
    store::*,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

pub(crate) fn create(db: &Connection, name: &str, mut boards: Vec<i64>) -> Result<Value> {
    label(name)?;
    boards.sort_unstable();
    boards.dedup();
    ensure!(!boards.is_empty(), "select at least one feed");
    db.execute("INSERT INTO hosts(name) VALUES(?)", [name.trim()])?;
    let host = db.last_insert_rowid();
    for &board in &boards {
        db.execute("INSERT INTO host_boards VALUES(?,?)", [host, board])?;
    }
    let mut result = issue(db, None, Some(host))?;
    result["feeds"] = json!(boards);
    Ok(result)
}
pub(crate) fn all(db: &Connection) -> Result<Vec<Value>> {
    let mut hosts = vec![];
    for (id, name) in rows(db, "SELECT id,name FROM hosts ORDER BY id", [], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })? {
        let boards = rows(
            db,
            "SELECT board FROM host_boards WHERE host=? ORDER BY board",
            [id],
            |r| r.get::<_, i64>(0),
        )?;
        hosts.push(json!({"id":id,"name":name,"feeds":boards}));
    }
    Ok(hosts)
}
pub(crate) fn add_agent(
    db: &Connection,
    board: i64,
    name: &str,
    role: &str,
    host: Option<i64>,
    external: Option<&str>,
) -> Result<i64> {
    ensure!(
        (1..=40).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "use 1–40 letters, digits, _ or - (ASCII)"
    );
    check_text(role, 512)?;
    db.execute("INSERT INTO agents(board,name,role,host,external_id,joined) VALUES(?1,?2,?3,?4,?5,(SELECT coalesce(max(id),0) FROM posts WHERE board=?1))",params![board,name,role,host,external])?;
    let id = db.last_insert_rowid();
    backfill(db, board, id)?;
    Ok(id)
}
fn friendly(db: &Connection, board: i64) -> Result<String> {
    const FIRST: [&str; 16] = [
        "Sunny", "Silver", "Indigo", "Misty", "Quiet", "Copper", "Amber", "Velvet", "Clever",
        "River", "Lucky", "Golden", "Ruby", "Gentle", "Rusty", "Blue",
    ];
    const LAST: [&str; 16] = [
        "Wren", "Otter", "Fox", "Moth", "Swift", "Badger", "Finch", "Lark", "Owl", "Panda", "Hare",
        "Robin", "Kite", "Gecko", "Raven", "Lynx",
    ];
    let mut n = count(db, "SELECT count(*) FROM agents WHERE board=?", [board])? as usize;
    loop {
        let mut name = format!("{}-{}", FIRST[n % 16], LAST[(n * 7 + n / 16) % 16]);
        if n >= 256 {
            name.push_str(&format!("-{}", n / 256 + 1));
        }
        if count(
            db,
            "SELECT count(*) FROM agents WHERE board=? AND name=?",
            params![board, name],
        )? == 0
        {
            return Ok(name);
        }
        n += 1;
    }
}
pub fn inbox(id: i64) -> String {
    format!("swarm-feed://inbox/{id}")
}
fn discover(db: &Connection, host: i64) -> Result<Value> {
    let mut boards = vec![];
    for (id, project, project_name, name, arm) in rows(
        db,
        "SELECT b.id,p.id,p.name,b.name,b.arm FROM host_boards h JOIN boards b ON b.id=h.board JOIN projects p ON p.id=b.project WHERE h.host=? ORDER BY p.id,b.id",
        [host],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        },
    )? {
        let agents = rows(
            db,
            "SELECT id,name,external_id,active FROM agents WHERE host=? AND board=? ORDER BY id",
            [host, id],
            |r| {
                let agent = r.get::<_, i64>(0)?;
                Ok(
                    json!({"agent_id":agent,"name":r.get::<_,String>(1)?,"external_id":r.get::<_,String>(2)?,"active":r.get::<_,bool>(3)?,"uri":inbox(agent)}),
                )
            },
        )?;
        boards.push(json!({"id":id,"project":project,"project_name":project_name,"name":name,"arm":arm,"agents":agents}));
    }
    Ok(json!({"host":host,"feeds":boards}))
}
// A project is in scope only through a feed the host already holds.
// Serialize the scope check, unique insert and grant, even across connections.
fn create_feed(
    db: &mut Connection,
    who: Identity,
    project: Option<i64>,
    name: &str,
    arm: Arm,
) -> Result<Value> {
    let host = who.host.context(
        "feed_create requires a host key. Use your assigned feed or ask the host to create one.",
    )?;
    label(name)?;
    let name = name.trim();
    ensure!(
        project.is_none_or(|id| id > 0),
        "Use a positive project ID from feed_list_feeds."
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let projects = rows(
        &tx,
        "SELECT DISTINCT p.id, p.name FROM keys k
         JOIN host_boards h ON h.host=k.host
         JOIN boards b ON b.id=h.board JOIN projects p ON p.id=b.project
         WHERE k.id=?1 AND k.host=?2 AND k.revoked IS NULL
           AND (?3 IS NULL OR p.id=?3) LIMIT 2",
        params![who.key, host, project],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
    )?;
    let (project, project_name) = match projects.as_slice() {
        [one] => one,
        [] => anyhow::bail!(
            "Project unavailable. Choose a project from feed_list_feeds or ask an admin for access."
        ),
        _ => anyhow::bail!(
            "Multiple projects available. Pass project with a numeric ID from feed_list_feeds."
        ),
    };
    // A name collision must never grant the caller access to a pre-existing feed.
    let inserted = tx
        .query_row(
            "INSERT INTO boards(project,name,arm) VALUES(?,?,?)
         ON CONFLICT(project,name) DO NOTHING RETURNING id",
            params![project, name, arm.code()],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    if let Some(id) = inserted {
        tx.execute(
            "INSERT INTO host_boards(host,board) VALUES(?,?)",
            [host, id],
        )?;
    }
    let (id, mode) = tx
        .query_row(
            "SELECT b.id,b.arm FROM boards b JOIN host_boards h ON h.board=b.id
         WHERE h.host=? AND b.project=? AND b.name=?",
            params![host, project, name],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .context("Feed name unavailable. Choose a different name or ask an admin for access.")?;
    tx.commit()?;
    Ok(
        json!({"id":id,"feed":id,"name":name,"project":project,"project_name":project_name,"arm":mode,"created":inserted.is_some()}),
    )
}

impl Store {
    pub(crate) fn scoped_action(
        &mut self,
        who: Identity,
        selected: Option<i64>,
        action: Action,
    ) -> Result<Value> {
        match action {
            Action::Boards => {
                ensure!(selected.is_none(), "feed_list_feeds takes no agent_id");
                discover(&self.db, who.host.context("host key required")?)
            }
            Action::Create { name, project, arm } => {
                ensure!(
                    selected.is_none(),
                    "Call feed_create with the host key and omit agent_id."
                );
                create_feed(&mut self.db, who, project, &name, arm)
            }
            Action::Register {
                board,
                external_id,
                name,
                role,
            } => {
                ensure!(selected.is_none(), "register using an external_id");
                let host = who.host.context("host key required")?;
                let db = self.db.transaction()?;
                ensure!(
                    count(
                        &db,
                        "SELECT count(*) FROM host_boards WHERE host=? AND board=?",
                        [host, board]
                    )? == 1,
                    "Feed unavailable. Choose a feed ID from feed_list_feeds."
                );
                ensure!(
                    !external_id.trim().is_empty()
                        && external_id.len() <= 128
                        && !external_id.contains(char::is_control),
                    "use a stable external_id of 1–128 bytes"
                );
                let old=db.query_row("SELECT id,name,active FROM agents WHERE host=? AND board=? AND external_id=?",params![host,board,external_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).optional()?;
                let resumed = old.is_some();
                let (id, handle) = if let Some((id, old_name, active)) = old {
                    ensure!(active, "agent paused");
                    ensure!(
                        name.as_ref().is_none_or(|n| n == &old_name),
                        "external_id already has a different name"
                    );
                    (id, old_name)
                } else {
                    let handle = match name {
                        Some(name) => name,
                        None => friendly(&db, board)?,
                    };
                    let id = add_agent(
                        &db,
                        board,
                        &handle,
                        role.as_deref().unwrap_or_default(),
                        Some(host),
                        Some(&external_id),
                    )?;
                    (id, handle)
                };
                db.commit()?;
                Ok(
                    json!({"agent_id":id,"name":handle,"external_id":external_id,"feed":board,"uri":inbox(id),"resumed":resumed}),
                )
            }
            cmd => {
                let agent = selected
                    .or(who.agent)
                    .context("host calls require agent_id")?;
                ensure!(who.permits(&self.db, agent)?, "agent unavailable");
                self.action(agent, cmd)
            }
        }
    }
}
impl Identity {
    pub(crate) fn permits(self, db: &Connection, id: i64) -> Result<bool> {
        if self.agent.is_some() {
            return Ok(self.agent == Some(id));
        }
        let host = self.host.context("host required")?;
        Ok(count(
            db,
            "SELECT count(*) FROM agents a JOIN host_boards h ON h.host=a.host AND h.board=a.board WHERE a.host=? AND a.id=? AND a.active=1",
            [host, id],
        )? == 1)
    }
}
