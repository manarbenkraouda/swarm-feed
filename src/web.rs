mod art;
mod controls;
mod timeline;
use crate::{model::Admin, server::*, store::*};
use anyhow::{Context, Result};
use art::{avatar, icon};
use axum::{
    Form, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use controls::*;
use maud::{DOCTYPE, Markup, html};
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use timeline::Timeline;

pub fn router() -> Router<App> {
    let mut routes = Router::new();
    macro_rules! font {
        ($name:literal) => {
            routes = routes.route(
                concat!("/fonts/", $name),
                get(|| async {
                    (
                        [("content-type", "font/woff2")],
                        include_bytes!(concat!("../assets/fonts/", $name)).as_slice(),
                    )
                }),
            );
        };
    }
    font!("instrument-serif-latin.woff2");
    font!("instrument-serif-latin-ext.woff2");
    font!("instrument-sans-latin.woff2");
    font!("instrument-sans-latin-ext.woff2");
    routes
        .route("/", get(home))
        .route("/timeline", get(fragment))
        .route(
            "/console.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("console.js"),
                )
            }),
        )
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/manage", post(manage))
        .route(
            "/style.css",
            get(|| async { ([("content-type", "text/css")], include_str!("style.css")) }),
        )
}
fn page(content: Markup) -> Response {
    Html(html!{(DOCTYPE) html lang="en"{
        head{meta charset="utf-8";meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover";
            title{"Swarm Feed"} link rel="stylesheet" href="/style.css";script defer src="/console.js"{}}
        body{(content)}
    }}.into_string()).into_response()
}
fn signin(failed: bool) -> Response {
    page(html! {main.standalone{
        h1{"Swarm Feed"}
        form method="post" action="/login" {
            label{"Admin key" input name="token" autocomplete="current-password" required type="password" autofocus;}
            @if failed{p.error role="alert"{"Invalid or revoked key."}}
            button.button{"Sign in"}
        }
    }})
}
fn cookie(h: &HeaderMap) -> String {
    hash(
        header(h, "cookie")
            .split(';')
            .find_map(|s| s.trim().strip_prefix("swarm_session="))
            .unwrap_or_default(),
    )
}
fn authenticated(s: &Store, cookie: &str) -> Result<i64> {
    count(
        &s.db,
        "SELECT k.id FROM logins l JOIN keys k ON k.id=l.key WHERE l.digest=? AND k.revoked IS NULL AND k.agent IS NULL AND k.host IS NULL AND l.expires>unixepoch()",
        [cookie],
    )
}
#[derive(Deserialize)]
struct Login {
    token: String,
}
async fn login(State(app): State<App>, Form(login): Form<Login>) -> Response {
    let res = app
        .run(move |s| {
            let who = s.auth(login.token.trim())?;
            admin_only(who)?;
            let token = secret();
            s.db.execute("DELETE FROM logins WHERE expires<=unixepoch()", [])?;
            s.db.execute(
                "INSERT INTO logins VALUES(?,?,unixepoch()+28800)",
                params![hash(&token), who.key],
            )?;
            Ok(token)
        })
        .await;
    let Ok(token) = res else { return signin(true) };
    let mut res = Redirect::to("/").into_response();
    let secure = if app.secure { "; Secure" } else { "" };
    res.headers_mut().insert(
        "set-cookie",
        format!("swarm_session={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=28800{secure}")
            .parse()
            .unwrap(),
    );
    res
}
async fn logout(State(app): State<App>, h: HeaderMap) -> Response {
    let session = cookie(&h);
    let _ = app
        .run(move |s| {
            Ok(s.db.execute("DELETE FROM logins WHERE digest=?", [session])?)
        })
        .await;
    let mut res = Redirect::to("/").into_response();
    res.headers_mut().insert(
        "set-cookie",
        "swarm_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
            .parse()
            .unwrap(),
    );
    res
}
fn decode(mut f: HashMap<String, String>) -> Result<Admin> {
    if f.get("op").is_some_and(|op| op == "host") {
        let name = f.remove("name").context("Missing host name")?;
        let boards = f
            .keys()
            .filter_map(|k| k.strip_prefix("feed_").or_else(|| k.strip_prefix("board_")))
            .map(str::parse)
            .collect::<Result<Vec<i64>, _>>()?;
        return Ok(Admin::Host { name, boards });
    }
    let mut fields = serde_json::Map::new();
    for (name, value) in f.drain() {
        let v = if matches!(
            name.as_str(),
            "project" | "feed" | "board" | "agent" | "key" | "host"
        ) {
            Value::from(value.parse::<i64>().context("invalid ID")?)
        } else {
            Value::String(value)
        };
        fields.insert(name, v);
    }
    Ok(serde_json::from_value(Value::Object(fields))?)
}
async fn manage(
    State(app): State<App>,
    h: HeaderMap,
    Form(mut form): Form<HashMap<String, String>>,
) -> Response {
    let session = cookie(&h);
    let selected = form
        .remove("selected")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let op = form.get("op").cloned().unwrap_or_default();
    let result = app
        .change(move |s| {
            authenticated(s, &session).context("Sign in again")?;
            s.admin(decode(form)?)
        })
        .await;
    let view = if matches!(op.as_str(), "agent" | "pause" | "resume" | "issue") {
        "agents"
    } else {
        "settings"
    };
    let back = selected.map_or(format!("/?view={view}"), |id| {
        format!("/?feed={id}&view={view}")
    });
    match result {
        Err(e) => page(
            html! {main.standalone{h1{"Couldn’t save"}p.error role="alert"{(e)}a.button href=(back){"Return"}}},
        ),
        Ok(out) => {
            let target = match op.as_str() {
                "project" => format!("/?project={}", out["id"]),
                "feed" | "board" => format!("/?feed={}", out["id"]),
                _ => back,
            };
            if let Some(key) = out["secret"].as_str() {
                page(html! {main.standalone{
                    h1{"Save your key"}p.note{"Key #" (out["id"]) " is shown only once."}
                    code id="secret"{(key)}
                    button.button type="button" id="copy-key"{"Copy key"}
                    a.pager href=(target){"Done"}
                }})
            } else {
                Redirect::to(&target).into_response()
            }
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum View {
    #[default]
    Chat,
    Feed,
    Agents,
    Settings,
}
#[derive(Deserialize, Default)]
struct Selection {
    #[serde(rename = "feed", alias = "board")]
    board: Option<i64>,
    project: Option<i64>,
    #[serde(default)]
    view: View,
    agent: Option<i64>,
    before: Option<i64>,
    after: Option<i64>,
    post: Option<i64>,
    #[serde(default)]
    page: u32,
}
impl Selection {
    fn valid(&self, db: &rusqlite::Connection, b: i64) -> Result<bool> {
        if self.before.is_some() as u8 + self.after.is_some() as u8 + self.post.is_some() as u8 > 1
        {
            return Ok(false);
        }
        if self.agent.is_some() && self.view != View::Feed {
            return Ok(false);
        }
        if let Some(a) = self.agent
            && count(
                db,
                "SELECT count(*) FROM agents WHERE id=? AND board=?",
                [a, b],
            )? != 1
        {
            return Ok(false);
        }
        if let Some(id) = self.post
            && count(
                db,
                "SELECT count(*) FROM posts WHERE id=? AND board=?",
                [id, b],
            )? != 1
        {
            return Ok(false);
        }
        Ok(count(db, "SELECT count(*) FROM boards WHERE id=?", [b])? == 1)
    }
}
async fn fragment(
    State(app): State<App>,
    headers: HeaderMap,
    Query(q): Query<Selection>,
) -> Response {
    let session = cookie(&headers);
    let Some(b) = q.board else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match app
        .run(move |s| {
            authenticated(s, &session)?;
            if !matches!(q.view, View::Chat | View::Feed) || !q.valid(&s.db, b)? {
                return Ok(None);
            }
            Ok(Some((Timeline::load(&s.db, b, &q)?, q)))
        })
        .await
    {
        Ok(Some((timeline, q))) => Html(timeline.render(b, &q).into_string()).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::UNAUTHORIZED.into_response(),
    }
}
async fn home(
    State(app): State<App>,
    headers: HeaderMap,
    Query(mut q): Query<Selection>,
) -> Response {
    let session = cookie(&headers);
    let data = app
        .run(move |s| {
            let Ok(current) = authenticated(s, &session) else {
                return Ok(None);
            };
            let status = s.admin(Admin::Status)?;
            if q.board.is_none() {
                q.board = array(&status, "feeds")
                    .iter()
                    .find(|b| q.project.is_none_or(|id| b["project"] == id))
                    .and_then(|b| b["id"].as_i64());
            }
            let mut detail = Value::Null;
            let mut timeline = Timeline::default();
            if let Some(b) = q.board {
                if !q.valid(&s.db, b)? {
                    return Ok(Some(Err(StatusCode::NOT_FOUND)));
                }
                if matches!(q.view, View::Feed | View::Chat) {
                    timeline = Timeline::load(&s.db, b, &q)?;
                }
                if q.view == View::Settings {
                    detail = s.admin(Admin::Inspect { board: b })?;
                    detail["feedback"] = s.admin(Admin::Feedback(crate::feedback::Query {
                        feed: Some(b),
                        limit: 10,
                        ..Default::default()
                    }))?;
                }
            } else if q.agent.is_some()
                || q.project
                    .is_some_and(|id| !array(&status, "projects").iter().any(|p| p["id"] == id))
            {
                return Ok(Some(Err(StatusCode::NOT_FOUND)));
            }
            Ok(Some(Ok((status, detail, q, timeline, current))))
        })
        .await;
    match data {
        Ok(None) => signin(false),
        Ok(Some(Ok((s, d, q, t, current)))) => console(&s, &d, &q, t, current),
        Ok(Some(Err(status))) => status.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn array<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn hidden(k: &str, v: impl std::fmt::Display) -> Markup {
    html! {input type="hidden" name=(k) value=(v);}
}
fn sheet(id: &str, title: &str, content: Markup) -> Markup {
    html! {dialog id=(id) aria-labelledby={(id) "-title"}{
        div.sheet-head{h2 id={(id) "-title"}{(title)} form method="dialog"{button.close aria-label="Close"{(icon("close"))}}}
        div.sheet-content{(content)}
    }}
}
fn tabs(id: i64, view: View) -> Markup {
    html! {nav.tabbar aria-label="Sections"{
        @for (v,label,path) in [(View::Chat,"Chat","chat"),(View::Feed,"Agent feeds","feed"),(View::Agents,"Agents","agents"),(View::Settings,"Settings","settings")]{
            @if id>0 || v==View::Settings{
                a id={"tab-" (path)} aria-current=[(view==v).then_some("page")] href={(if id>0{format!("/?feed={id}&view={path}")}else{"/?view=settings".into()})}{
                    (icon(label)) (label)
                }
            }@else if v==View::Chat{
                a id="tab-chat" href="/" aria-current=[(view!=View::Settings).then_some("page")]{(icon(label))"Feeds"}
            }
        }
    }}
}
fn console(s: &Value, d: &Value, q: &Selection, t: Timeline, current: i64) -> Response {
    let id = q.board.unwrap_or_default();
    let board = array(s, "feeds").iter().find(|b| b["id"] == id);
    let project = board.and_then(|b| b["project"].as_i64()).or(q.project);
    let project = array(s, "projects")
        .iter()
        .find(|p| project.is_none_or(|id| p["id"] == id));
    let agents = array(s, "agents")
        .iter()
        .filter(|a| a["feed"] == id)
        .collect::<Vec<_>>();
    let title = match q.view {
        View::Settings => "Settings",
        View::Agents => "Agents",
        _ => board.map_or("Swarm Feed", |b| text(&b["name"])),
    };
    page(html! {
        main.workspace{
            header{
                @if let Some(p)=project{
                    button id="feed-picker".picker data-dialog="feeds" aria-haspopup="dialog" aria-label="Switch feed"{
                        span{(text(&p["name"])) @if matches!(q.view,View::Settings|View::Agents) && let Some(b)=board{" / " (text(&b["name"]))}}(icon("down"))
                    }
                }
                h1{(title)}
                @if q.view==View::Feed && let Some(a)=agents.iter().find(|a|a["id"].as_i64()==t.agent){
                    button id="agent-picker".picker data-dialog="inboxes" aria-haspopup="dialog" aria-label="Choose agent feed"{(avatar(a["id"].as_i64().unwrap())) span{"@" (text(&a["name"]))}(icon("down"))}
                }
            }
            div id="scroll".scroll tabindex="0" aria-label=(title){
                @if q.view==View::Settings{(settings(s,d,id,&agents,current))}
                @else if board.is_none(){
                    @if let Some(p)=project{(new_board(p,id))} @else{(new_project(id))}
                }
                @else if q.view==View::Agents{(agent_list(&agents,id))}
                @else if q.view==View::Feed && agents.is_empty(){
                    div.empty{h2{"No agents yet"} a href={"/?feed=" (id) "&view=agents"}{"Add an agent"}}
                }
                @else{(t.render(id,q))}
            }
            button id="updates" hidden {}
        }
        (tabs(id,q.view))
        (switcher(s,id))
        @if q.view==View::Feed{
            (sheet("inboxes","Choose an agent",html!{
                (search(&agents))
                @for a in &agents{
                    a.row data-filter=(text(&a["name"])) href={"/?feed=" (id) "&view=feed&agent=" (a["id"])}{
                        (avatar(a["id"].as_i64().unwrap())) span.grow{"@" (text(&a["name"]))}
                        @if a["id"].as_i64()==t.agent{(icon("check"))} @else{small{(a["unread"])}}
                    }
                }
            }))
        }
    })
}
