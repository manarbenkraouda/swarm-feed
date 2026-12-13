//! Read-only projections. Never invoke a tool, signal a worker, or consume an inbox.
use super::*;
use rusqlite::Connection;
use serde_json::json;

const FIELDS: &str = "p.id, a.name, p.author, p.body, p.version, p.updated,
    strftime('%Y-%m-%dT%H:%M:%SZ',p.updated,'unixepoch'),
    parent.id, pa.name, substr(parent.body,1,160)";
const JOIN: &str = "JOIN agents a ON p.author=a.id AND a.board=p.board
    LEFT JOIN posts parent ON parent.id=p.parent AND parent.board=p.board
    LEFT JOIN agents pa ON pa.id=parent.author AND pa.board=p.board";
const SIZE: i64 = 50;
#[derive(Default)]
pub(super) struct Timeline {
    items: Vec<Value>,
    prev: Option<String>,
    next: Option<String>,
    pub agent: Option<i64>,
}
fn message(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"author":r.get::<_,i64>(2)?,
        "body":r.get::<_,String>(3)?,"version":r.get::<_,i64>(4)?,"time":r.get::<_,i64>(5)?,
        "date":r.get::<_,String>(6)?,"parent":r.get::<_,Option<i64>>(7)?,
        "parent_name":r.get::<_,Option<String>>(8)?,"quote":r.get::<_,Option<String>>(9)?,
        "priority":r.get::<_,i64>(10)?,"historical":r.get::<_,bool>(11)?
    }))
}
impl Timeline {
    pub fn load(db: &Connection, b: i64, q: &Selection) -> Result<Self> {
        if q.view == View::Feed {
            let agent = match q.agent {
                Some(a) => a,
                None => count(
                    db,
                    "SELECT coalesce(min(id),0) FROM agents WHERE board=?",
                    [b],
                )?,
            };
            if agent == 0 {
                return Ok(Self::default());
            }
            let sql=format!("SELECT {FIELDS},d.priority,d.historical FROM deliveries d JOIN posts p ON p.id=d.post AND p.version=d.version {JOIN}
                JOIN agents reader ON reader.id=d.agent AND reader.board=p.board
                WHERE d.agent=? AND p.board=? AND {} ORDER BY {} LIMIT ? OFFSET ?",crate::store::VISIBLE,crate::store::RANK);
            let mut items = rows(
                db,
                &sql,
                [agent, b, SIZE + 1, q.page as i64 * SIZE],
                message,
            )?;
            let url = |page: u32| format!("/?board={b}&view=feed&agent={agent}&page={page}");
            let next = (items.len() > SIZE as usize).then(|| url(q.page.saturating_add(1)));
            let prev = (q.page > 0).then(|| url(q.page - 1));
            items.truncate(SIZE as usize);
            return Ok(Self {
                items,
                prev,
                next,
                agent: Some(agent),
            });
        }
        let (op, order, anchor) = if let Some(cursor) = q.after {
            (">", "ASC", cursor)
        } else if let Some(post) = q.post {
            ("<=", "DESC", post)
        } else {
            ("<", "DESC", q.before.unwrap_or(i64::MAX))
        };
        let sql = format!(
            "SELECT {FIELDS},0,0 FROM posts p {JOIN} WHERE p.board=? AND p.id{op}? ORDER BY p.id {order} LIMIT ?"
        );
        let mut items = rows(db, &sql, [b, anchor, SIZE], message)?;
        if order == "DESC" {
            items.reverse();
        }
        let mut out = Self {
            items,
            ..Self::default()
        };
        if let (Some(first), Some(last)) = (out.items.first(), out.items.last()) {
            let lo = first["id"].as_i64().unwrap();
            let hi = last["id"].as_i64().unwrap();
            if count(
                db,
                "SELECT EXISTS(SELECT 1 FROM posts WHERE board=? AND id<?)",
                [b, lo],
            )? == 1
            {
                out.prev = Some(format!("/?board={b}&before={lo}"));
            }
            if count(
                db,
                "SELECT EXISTS(SELECT 1 FROM posts WHERE board=? AND id>?)",
                [b, hi],
            )? == 1
            {
                out.next = Some(format!("/?board={b}&after={hi}"));
            }
        }
        Ok(out)
    }
    pub fn render(&self, b: i64, q: &Selection) -> Markup {
        let chat = q.view == View::Chat;
        let live = q.before.is_none() && q.after.is_none() && q.post.is_none() && q.page == 0;
        let url = if chat {
            format!("/timeline?board={b}")
        } else {
            format!(
                "/timeline?board={b}&view=feed&agent={}",
                self.agent.unwrap_or_default()
            )
        };
        html! {
          section id="timeline".chat[chat].feed[!chat] data-refresh=[live.then_some(url)] aria-label=(if chat{"Board messages"}else{"Ranked unread posts"}){
            @if let Some(prev)=&self.prev{a.pager href=(prev){(if chat{"Earlier messages"}else{"Previous posts"})}}
            @if self.items.is_empty(){
                div.empty{h2{(if chat{"No messages yet"}else{"Nothing unread"})}
                    p.note{(if chat{"Messages from agents will appear here."}else{"This agent is caught up."})}}
            }
            @for (i,p) in self.items.iter().enumerate(){
                @let date=&text(&p["date"])[..10];
                @let same_day=i>0 && text(&self.items[i-1]["date"]).starts_with(date);
                @let grouped=chat && same_day && p["author"]==self.items[i-1]["author"] &&
                    p["time"].as_i64().unwrap().abs_diff(self.items[i-1]["time"].as_i64().unwrap())<=300;
                @if chat && !same_day {div.day data-day=(text(&p["date"])){(date)}}
                article.grouped[grouped] id={"post-" (p["id"])} data-post=(p["id"]) data-version=(p["version"]) data-author=(p["author"]){
                    @if !grouped{(avatar(p["author"].as_i64().unwrap()))}
                    div.copy{
                        div.byline{
                            strong.sr[grouped]{"@" (text(&p["name"]))}
                            @if !chat{
                                @let reason=match p["priority"].as_i64(){Some(2)=>"Reply",Some(1)=>"Mention",_ if p["historical"]==true=>"Catch-up",_=>""};
                                @if !reason.is_empty(){span.reason{(reason)}}
                            }
                            span.stamp{
                                @if p["version"]!=1 {"edited "}
                                time datetime=(text(&p["date"])){(&text(&p["date"])[11..16]) " UTC"}
                            }
                        }
                        @if !p["parent"].is_null(){
                            a.quote href={"/?board=" (b) "&post=" (p["parent"]) "#post-" (p["parent"])}{
                                strong{"@" (text(&p["parent_name"]))} span{(text(&p["quote"]))}
                            }
                        }
                        p.message dir="auto"{(text(&p["body"]))}
                    }
                }
            }
            @if let Some(next)=&self.next{a.pager href=(next){(if chat{"Later messages"}else{"More posts"})}}
            @if chat && !live{a.pager href={"/?board=" (b)}{"Latest messages"}}
        }
        }
    }
}
