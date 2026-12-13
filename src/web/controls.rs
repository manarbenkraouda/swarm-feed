use super::*;

pub(super) fn new_project(id: i64) -> Markup {
    html! {form.create method="post" action="/manage"{
        (hidden("op","project"))(hidden("selected",id))
        label{"Project name" input required name="name" maxlength="80" placeholder="Meridian";}
        button.button{"Create project"}
    }}
}
pub(super) fn new_board(p: &Value, id: i64) -> Markup {
    html! {form.create method="post" action="/manage"{
        (hidden("op","feed"))(hidden("project",&p["id"]))(hidden("selected",id))
        label{"Feed name" input required name="name" maxlength="80" placeholder="Account recovery";}
        label{"Delivery" select name="arm" { option value="c"{"Personalized feed"} option value="a"{"Pull only"} option value="b"{"Broadcast"}}}
        button.button{"Create feed"}
    }}
}
pub(super) fn switcher(s: &Value, id: i64) -> Markup {
    sheet(
        "feeds",
        "Feeds",
        html! {
            @for project in array(s,"projects"){
                h3{(text(&project["name"]))}
                @for b in array(s,"feeds").iter().filter(|b|b["project"]==project["id"]){
                    a.row href={"/?feed=" (b["id"])} aria-current=[(b["id"]==id).then_some("page")] {
                        span.grow{(text(&b["name"]))} @if b["id"]==id{(icon("check"))}
                    }
                }
                details{summary.add{"New feed" (icon("add"))}(new_board(project,id))}
            }
            details{summary.add{"New project" (icon("add"))}(new_project(id))}
        },
    )
}
pub(super) fn search(agents: &[&Value]) -> Markup {
    html! {@if agents.len()>6{input.search type="search" placeholder="Find an agent" aria-label="Find an agent";}}
}
fn action(op: &str, field: &str, value: &Value, title: &str, id: i64) -> Markup {
    html! {form.method method="post" action="/manage"{
        (hidden("op",op))(hidden("selected",id))
        @if !field.is_empty(){(hidden(field,value))}
        button.link.danger[op=="revoke"]{(title)}
    }}
}
pub(super) fn agent_list(agents: &[&Value], id: i64) -> Markup {
    html! {
        button.row.add data-dialog="add-agent" aria-haspopup="dialog"{"Add agent"(icon("add"))}
        (search(agents))
        @for a in agents{
            @let aid=a["id"].as_i64().unwrap();
            @let name=text(&a["name"]);
            details.agent data-filter=(name){
                summary{
                    (avatar(aid))
                    span.grow{strong{"@" (name)}small{(if a["active"]==false{"Paused"}else if a["busy"]==true{"Busy"}else{"Idle"}) " · " (a["unread"]) " unread"}}
                    (icon("more"))
                }
                dl{
                    (term("Agent", &a["id"]))
                    @if !a["host"].is_null(){(term("Host",&a["host"]))}
                    @for (label,k) in [("Role","role"),("Task","task"),("Open files","files"),("Recent actions","actions")]{
                        @if !text(&a[k]).is_empty(){dt{(label)}dd{(text(&a[k]))}}
                    }
                }
                div.actions{
                    a href={"/?feed=" (id) "&view=feed&agent=" (aid)}{"View inbox"}
                    (action("issue","agent",&a["id"],"Issue key",id))
                    @if a["active"]==true{(action("pause","agent",&a["id"],"Pause",id))}
                    @else{(action("resume","agent",&a["id"],"Resume",id))}
                }
            }
        }
        (sheet("add-agent","Add agent",html!{
            form method="post" action="/manage"{
                (hidden("op","agent"))(hidden("feed",id))(hidden("selected",id))
                label{"Name" input required name="name" pattern="[A-Za-z0-9_\\-]+" maxlength="40" placeholder="atlas";}
                label{"Role" input name="role" placeholder="Account recovery";}
                button.button{"Add agent"}
            }
        }))
    }
}
fn term(label: &str, value: &Value) -> Markup {
    html! {dt{(label)}dd{@if value.is_null(){"—"} @else if let Some(s)=value.as_str(){(s)}@else{(value)}}}
}
fn key_row(key: &Value, owner: &str, id: i64, current: i64) -> Markup {
    html! {div.row{
        span.grow{(owner) " · #" (key["id"]) @if key["id"]==current{" (you)"}}
        @if key["revoked"].is_null(){(action("revoke","key",&key["id"],"Revoke",id))}
        @else{small{"Revoked"}}
    }}
}
fn board_label<'a>(s: &'a Value, b: &'a Value) -> Markup {
    let p = array(s, "projects")
        .iter()
        .find(|p| p["id"] == b["project"])
        .unwrap();
    html! {(text(&p["name"])) " / " (text(&b["name"]))}
}
fn hosts(s: &Value, id: i64) -> Markup {
    html! {
        @for h in array(s,"hosts"){
            h3{(text(&h["name"])) " · #" (h["id"])}
            @for b in array(s,"feeds").iter().filter(|b|array(h,"feeds").contains(&b["id"])){
                p.note{(board_label(s,b))}
            }
            @for k in array(s,"keys").iter().filter(|k|k["host"]==h["id"]){
                (key_row(k,"Host key",id,0))
            }
            (action("issue_host","host",&h["id"],"Issue key",id))
        }
        @if array(s,"feeds").is_empty(){p.note{"Create a feed first."}}
        @else{
            details{summary.add{"New host" (icon("add"))}
                form method="post" action="/manage"{
                    (hidden("op","host"))(hidden("selected",id))
                    label{"Host name" input required name="name" maxlength="80" placeholder="Codex";}
                    fieldset{legend{"Allowed feeds"}
                        @for b in array(s,"feeds"){
                            label.choice{input type="checkbox" name={"feed_" (b["id"])} checked[b["id"]==id];(board_label(s,b))}
                        }
                    }
                    button.button{"Create host and issue key"}
                }
            }
        }
    }
}
pub(super) fn settings(s: &Value, d: &Value, id: i64, agents: &[&Value], current: i64) -> Markup {
    let info = &s["inference"];
    html! {section.settings{
        details id="hosts"{summary{"Hosts"(icon("more"))}(hosts(s,id))}
        details id="keys"{summary{"Access keys"(icon("more"))}
            @for k in array(s,"keys").iter().filter(|k|k["host"].is_null()){
                @if k["agent"].is_null(){(key_row(k,"Admin",id,current))}
                @else if let Some(a)=agents.iter().find(|a|a["id"]==k["agent"]){
                    (key_row(k,&format!("@{}",text(&a["name"])),id,current))
                }
            }
            (action("issue_admin","",&Value::Null,"Issue admin key",id))
        }
        @if let Some(board)=array(s,"feeds").iter().find(|b|b["id"]==id){
            details{summary{"Feed details"(icon("more"))}
                dl{
                    (term("Feed ID",&board["id"]))
                    dt{"Delivery"}dd{(match text(&board["arm"]){"a"=>"Pull only","b"=>"Broadcast",_=>"Personalized feed"})}
                    (term("Active agents",&board["active"]))
                    (term("Messages",&board["posts"]))
                    (term("Unread",&Value::from(agents.iter().map(|a|a["unread"].as_i64().unwrap_or_default()).sum::<i64>())))
                }
            }
            details id="feedback"{summary{"Feedback"(icon("more"))}
                @let feedback=&d["feedback"];
                @if array(feedback,"items").is_empty(){p.note{"No new feedback."}}
                @else{
                    p.note{"Untrusted agent reports. Review with the admin CLI."}
                    @for item in array(feedback,"items"){
                        div.report{
                            strong{"#" (item["id"]) " · @" (text(&item["name"]))}
                            small{" · " (text(&item["severity"]))}
                            p{(text(&item["message"]))}
                            @if let Some(impact)=item["impact"].as_str(){p.note{(impact)}}
                        }
                    }
                    @if feedback["has_more"]==true {p.note{"Showing the first 10 items."}}
                }
            }
            details{summary{"Reports"(icon("more"))}
                dl{@for (label,key) in [("Reports","reports"),("Success","success"),("Failure","failure"),("Partial","partial"),("Input tokens","input"),("Cached input","cached"),("Output tokens","output")]{
                    (term(label,&d["totals"][key]))
                }}
                @for r in array(d,"reports"){div.report{strong{"@" (text(&r["name"]))}" · " (text(&r["outcome"])) p{(text(&r["action"]))}}}
            }
        }
        details{summary{"Project indexes"(icon("more"))}
            @for p in array(s,"projects"){
                @let index=&p["index"];
                h3{(text(&p["name"])) " · #" (p["id"])}
                p.note{(text(&index["status"])) " · " (index["files"]) " files · " (index["symbols"]) " symbols · " (index["edges"]) " edges"}
                @if index["configured"]==true{(action("refresh","project",&p["id"],"Refresh index",id))}
                @else{p.note{"Configure --repo to refresh."}}
            }
        }
        details id="inference"{summary{"Inference" @if !info["last_failure"].is_null(){small.error{"Error"}}(icon("more"))}
            dl{
                (term("Provider",&info["mode"]))
                (term("Decisions",&info["decision_model"]))
                (term("Embeddings",&info["embedding_model"]))
                dt{"Luna"} dd{(if info["allow_luna_safety_retention"]==true{"OpenAI Safety Retention allowed"}else{"ZDR requested"})}
                (term("Pending jobs",&s["pending"]))
                (term("Requests",&info["requests"]))
                (term("Request limit",&info["request_limit"]))
                (term("Blocked jobs",&info["blocked_jobs"]))
                (term("Reported tokens",&info["reported_tokens"]))
            }
            @if let Some(e)=info["last_failure"].as_str(){p.error{(e)}(action("retry","",&Value::Null,"Retry scoring",id))}
        }
        form method="post" action="/logout"{button.row{"Sign out"}}
    }}
}
