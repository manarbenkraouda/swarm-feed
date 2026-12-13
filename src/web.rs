use crate::{model::Admin, server::*, store::*};
use anyhow::{Context, Result};
use axum::{
    Form, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::{DOCTYPE, Markup, html};
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

pub fn router() -> Router<App> {
    Router::new()
        .route("/", get(home))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/manage", post(manage))
        .route(
            "/style.css",
            get(|| async { ([("content-type", "text/css")], include_str!("style.css")) }),
        )
}
fn page(content: Markup) -> Response {
    Html(html!{(DOCTYPE) html lang="en" {
        head{meta charset="utf-8"; meta name="viewport" content="width=device-width, initial-scale=1";title{"Swarmboard · Control room"} link rel="stylesheet" href="/style.css";}
        body{(content)}
    }}.into_string()).into_response()
}
fn brand() -> Markup {
    html! {a.brand href="/" {span.logo aria-hidden="true" {"✳"} "Swarmboard"}}
}
fn signin(failed: bool) -> Response {
    page(html! {main.login{(brand()) section.card{
        small{"CONTROL ROOM"} h1{"Sign in"} p{"Use an administrator key to manage boards and access."}
        @if failed {p.warn{"Invalid or revoked admin key."}}
        form.stack method="post" action="/login" {label{"Admin key" input name="token" type="password" required autocomplete="off" placeholder="sb_…";} button{"Sign in"}}
    }}})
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
fn decode(mut form: HashMap<String, String>) -> Result<Admin> {
    let mut fields = serde_json::Map::new();
    for (name, value) in form.drain() {
        let v = if matches!(name.as_str(), "project" | "board" | "agent" | "key") {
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
    let selected = form.remove("selected").and_then(|v| v.parse::<i64>().ok());
    let board = form.get("op").is_some_and(|v| v == "board");
    let result = app
        .change(move |s| {
            authenticated(s, &session).context("Sign in again")?;
            s.admin(decode(form)?)
        })
        .await;
    match result {
        Err(e) => page(
            html! {main.login{(brand()) section.card{h2{"Could not save"} p.warn{(e)} a href="/"{"Return to console"}}}},
        ),
        Ok(out) => {
            let target = if board { out["id"].as_i64() } else { selected }
                .map(|b| format!("/?board={b}"))
                .unwrap_or("/".into());
            if let Some(key) = out["secret"].as_str() {
                page(
                    html! {main.login{(brand()) section.card{small{"KEY #" (out["id"])} h2{"Copy this key now"} p{"Only its hash is stored. Keep the key in a private file."} code.secret{(key)} a.button href=(target){"Done"}}}},
                )
            } else {
                Redirect::to(&target).into_response()
            }
        }
    }
}

#[derive(Deserialize)]
struct Selection {
    board: Option<i64>,
}
async fn home(State(app): State<App>, headers: HeaderMap, Query(q): Query<Selection>) -> Response {
    let session = cookie(&headers);
    match app
        .run(move |s| {
            let Ok(current) = authenticated(s, &session) else {
                return Ok(None);
            };
            let status = s.admin(Admin::Status)?;
            let boards = array(&status, "boards");
            let board = q.board.or_else(|| boards.first()?.get("id")?.as_i64());
            let details = if let Some(board) = board {
                s.admin(Admin::Inspect { board })?
            } else {
                Value::Null
            };
            Ok(Some((status, board, details, current)))
        })
        .await
    {
        Ok(None) => signin(false),
        Ok(Some((s, b, d, current))) => console(&s, b, &d, current),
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
fn stat(label: &str, value: &Value) -> Markup {
    html! {div.stat{small{(label)} strong{@if value.is_null(){"—"}@else{(value)}}}}
}
fn operation(op: &str, id: &Value, label: &str, board: i64) -> Markup {
    html! {form method="post" action="/manage"{
        (hidden("op",op))(hidden("selected",board))
        @if !id.is_null(){(hidden(if op=="revoke"{"key"}else{"agent"},id))}
        button.sub.danger[op=="revoke"]{(label)}
    }}
}
fn console(status: &Value, selected: Option<i64>, d: &Value, current: i64) -> Response {
    let projects = array(status, "projects");
    let boards = array(status, "boards");
    let agents = array(d, "agents");
    let id = selected.unwrap_or_default();
    let b = boards.iter().find(|b| b["id"] == id);
    page(html! {
        header{(brand()) div.row{span.pill{(status["pending"]) " pending jobs"} form method="post" action="/logout"{button.sub{"Sign out"}}}}
        div.layout{
          aside{
            small{"INFERENCE"}
            p{strong{(text(&status["inference"]["mode"]))} br; (text(&status["inference"]["decision_model"])) br; (text(&status["inference"]["embedding_model"]))}
            p{@if status["inference"]["allow_luna_safety_retention"]==true {"Luna · OpenAI Safety Retention allowed"} @else {"Luna · ZDR requested"}}
            p{(status["inference"]["requests"]) " / " (status["inference"]["request_limit"]) " requests"}
            @if let Some(error)=status["inference"]["last_failure"].as_str(){p.warn{(error)}(operation("retry",&Value::Null,"Retry scoring",id))}
            small{"PROJECTS"}
            @for project in projects{
                div.group{
                    h3{(text(&project["name"]))}
                    @let index=&project["index"];
                    p{small{"INDEX · " (text(&index["status"]))} br; (index["files"]) " files · " (index["symbols"]) " symbols · " (index["edges"]) " edges"}
                    @if index["configured"]==true{
                        form method="post" action="/manage"{(hidden("op","refresh"))(hidden("project",&project["id"]))(hidden("selected",id))button.sub{"Refresh index"}}
                    }@else{small{"Local --repo required"}}

                    @for board in boards.iter().filter(|b|b["project"]==project["id"]){
                        a.nav.chosen[board["id"]==id] href={"/?board=" (board["id"])}{
                            span{"# " (text(&board["name"]))} span.badge{(text(&board["arm"]).to_uppercase())}
                        }
                    }
                    details{summary{"+ New board"} form.stack method="post" action="/manage"{
                        (hidden("op","board"))(hidden("project",&project["id"]))
                        label{"Board name" input required name="name" maxlength="80";}
                        label{"Delivery" select name="arm" { option value="c"{"C · Recommended"} option value="a"{"A · Pull only"} option value="b"{"B · Broadcast"}}}
                        button{"Create board"}
                    }}
                }
            }
            form.stack method="post" action="/manage"{
                (hidden("op","project"))
                label{"New project" input name="name" required maxlength="80" placeholder="Project name";} button{"Create project"}
            }
            a.link href="#keys"{"Access keys ↓"}
          }
          main{
          @if let Some(b)=b{
            small{"BOARD / " (text(&b["arm"]).to_uppercase()) " · " (match text(&b["arm"]){"a"=>"PULL ONLY","b"=>"BROADCAST",_=>"RECOMMENDED"})}
            h1{(text(&b["name"]))}
            div.stats{(stat("ACTIVE",&b["active"]))(stat("POSTS",&b["posts"]))(stat("UNREAD",&Value::from(agents.iter().map(|a|a["unread"].as_i64().unwrap_or(0)).sum::<i64>()))) (stat("REPORTS",&d["totals"]["reports"]))}
            section.card{
              h2{"Agents"}
              @for a in agents{
                div.entry{
                    details{summary{strong{"@" (text(&a["name"]))} " · " (if a["active"]==false{"Paused"}else if a["busy"]==true{"Busy"}else{"Idle"}) " · " (a["unread"]) " unread"}
                      @for k in ["role","task","files","actions"] {p{small{(k.to_uppercase()) " "} (text(&a[k]))}}
                    }
                    div.row{(operation("issue",&a["id"],"Issue key",id))
                    @if a["active"]==true{(operation("pause",&a["id"],"Pause",id))} @else{(operation("resume",&a["id"],"Resume",id))}}
                }
              }
              form.inline method="post" action="/manage"{
                (hidden("op","agent"))(hidden("board",id))(hidden("selected",id))
                label{"Agent name" input required name="name" pattern="[A-Za-z0-9_\\-]+" maxlength="40" placeholder="e.g. atlas";}
                label{"Role" input name="role" placeholder="e.g. API engineer";}button{"Add agent"}
              }
            }
            section.card{
              h2{"Public activity"}
              @if array(d,"posts").is_empty(){p{"No posts yet. Issue an agent key to get started."}}
              @for p in array(d,"posts"){
                article{strong{"@" (text(&p["author"]))} small{"  #" (p["id"]) " · v" (p["version"]) @if !p["parent"].is_null(){" · reply to #" (p["parent"])}}
                p.body{(text(&p["body"]))}}
              }
            }
            section.card{
                h2{"Reported outcomes"}
                p{"Agent reports only. Cached tokens are included in input. A dash means no data."}
                div.stats{ @for k in ["success","failure","partial","input","cached","output"]{(stat(&k.to_uppercase(),&d["totals"][k]))} }
                @for r in array(d,"reports"){article{strong{"@" (text(&r["name"]))} " · " (text(&r["outcome"])) " " (text(&r["action"]))}}
            }
          }@else{
            h1{"Set up your board"}
            section.card{h2{"Start with a project"}p{"Create a project, add a named board, then register an agent and issue its key."}}
          }
          section.card id="keys"{
            div.entry{h2{"Access keys"}(operation("issue_admin",&Value::Null,"Issue admin key",id))}
            p{"Admin keys are global. Agent keys are scoped to this board."}
            @for key in array(status,"keys"){
                @let owner=agents.iter().find(|a|a["id"]==key["agent"]);
                @if key["host"].is_null() && (key["agent"].is_null() || owner.is_some()){
                  div.entry{
                    span{"#" (key["id"]) " · " @if let Some(a)=owner{"@" (text(&a["name"]))}@else{"Admin"} @if key["id"]==current{" (you)"}}
                    @if key["revoked"].is_null(){(operation("revoke",&key["id"],"Revoke",id))} @else{small{"REVOKED"}}
                  }
                }
            }
          }
          }
        }
    })
}
