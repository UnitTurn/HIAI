//! A separate loopback origin for a read-only desktop background. This router
//! never holds the workbench bearer, action handlers or shutdown capability.
use super::{Directories, allow, event_stream, harden, project_id, traffic};
use crate::projects::Library;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone)]
struct Board {
    host: String,
    auth: String,
    opener: Option<String>,
    library: Arc<Library>,
    directories: Arc<Mutex<Directories>>,
    events: watch::Receiver<bool>,
    // Public IDs are independent of both the grant and the bearer. A stale
    // alias is never sufficient for access: traffic checks the grant twice.
    aliases: Arc<Mutex<HashMap<String, String>>>,
}

fn navigation(headers: &HeaderMap, host: &str, opener: Option<&str>) -> bool {
    opener.is_some()
        && headers.get(header::HOST).is_some_and(|v| v == host)
        && headers
            .get("sec-fetch-site")
            .is_some_and(|v| v == "same-site")
        && headers
            .get("sec-fetch-mode")
            .is_some_and(|v| v == "navigate")
        && headers
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "document")
        && headers
            .get(header::ORIGIN)
            .is_none_or(|v| Some(v.as_bytes()) == opener.map(str::as_bytes))
}

async fn secure(State(board): State<Board>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let headers = req.headers();
    let permitted = req.method() == Method::GET
        && (allow(headers, req.method(), path, &board.host, &board.auth)
            || (path == "/" && navigation(headers, &board.host, board.opener.as_deref())));
    if !permitted {
        return harden(StatusCode::FORBIDDEN.into_response());
    }
    harden(next.run(req).await)
}

fn directory(board: &Board) -> Result<Value> {
    // Replace subscriptions before reading team sizes, under the same lock
    // used by the workbench. Neither view can drop a newer subscription.
    let mut dirs = board
        .directories
        .lock()
        .map_err(|_| anyhow::anyhow!("watch"))?;
    dirs.sync(board.library.watch_paths()?);
    drop(dirs);
    let rows = board.library.board_teams()?;
    let mut aliases = board.aliases.lock().map_err(|_| anyhow::anyhow!("alias"))?;
    let mut previous: HashMap<_, _> = aliases
        .drain()
        .map(|(alias, grant)| (grant, alias))
        .collect();
    let mut teams = Vec::with_capacity(rows.len());
    for (grant, count) in rows {
        let alias = previous
            .remove(&grant)
            .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
        teams.push(json!({"id":alias,"members":count}));
        aliases.insert(alias, grant);
    }
    Ok(json!({"teams":teams}))
}

// Keep the preference order in ui/relations.js. Never transmit the label
// used to select a team leader, even when it is a custom user-defined title.
fn leader(members: &[Value]) -> Option<usize> {
    const TITLES: &[&str] = &[
        "总负责人",
        "项目负责人",
        "团队负责人",
        "项目统筹",
        "团队统筹",
    ];
    let rank = |m: &Value| {
        let role = m["role"].as_str().unwrap_or_default().to_ascii_lowercase();
        let title = m["title"].as_str().unwrap_or_default();
        let has = |words: &[&str]| words.iter().any(|word| title.contains(word));
        match role.as_str() {
            "lead" => 0,
            "leader" | "owner" | "team_lead" | "team-lead" => 1,
            _ if has(TITLES) => 2,
            _ if has(&["负责人", "统筹", "项目经理", "主编", "组长"]) => 3,
            "coord" | "manager" | "coordinator" | "editor" => 4,
            _ => 5,
        }
    };
    members
        .iter()
        .enumerate()
        .map(|(i, m)| (rank(m), i))
        .min()
        .filter(|(priority, _)| *priority < 5)
        .map(|(_, i)| i)
}

/// Rebuild from scalar fields, never redact a copy of a management response.
fn anonymous(alias: &str, page: &Value) -> Result<Value> {
    let roles = page["members"].as_array().context("roles")?;
    let lead = leader(roles);
    let mut members = Vec::with_capacity(roles.len());
    let mut names = HashMap::from([("operator", "operator".to_owned())]);
    for (i, member) in roles.iter().enumerate() {
        let private = member["role"].as_str().context("role")?;
        let role = format!("r{i}");
        members.push(json!({"role":role,"lead":lead==Some(i)}));
        ensure!(names.insert(private, role).is_none(), "ambiguous role");
    }
    let endpoint = |role: &Value| {
        names
            .get(role.as_str().context("endpoint")?)
            .context("unknown endpoint")
    };
    let mut messages = vec![];
    for m in page["messages"].as_array().context("edges")? {
        let from = endpoint(&m["from"])?;
        let to = endpoint(&m["to"])?;
        let fail = traffic::failed(m["route"].as_str().unwrap_or_default());
        messages.push(json!({"seq":m["seq"].as_u64().context("seq")?,
            "ts":m["ts"].as_u64().context("ts")?, "from":from, "to":to, "fail":fail}));
    }
    let reset = page["reset"].as_bool().context("reset")?;
    let mut result = json!({"project_id":alias,
        "generation":page["generation"].as_str().context("generation")?,
        "reset":reset, "more":page["more"].as_bool().context("more")?,
        "cursor":page["cursor"].as_u64().context("cursor")?, "members":members, "messages":messages});
    if !reset && let Some(rows) = page["updates"].as_array() {
        let mut updates = Vec::with_capacity(rows.len());
        for row in rows {
            updates.push(json!({"seq":row["seq"].as_u64().context("seq")?,
              "fail":traffic::failed(row["route"].as_str().unwrap_or_default())}));
        }
        result["updates"] = Value::Array(updates);
    }
    if reset {
        let gravity = &page["gravity"];
        let at = gravity["at"].as_u64().context("gravity timestamp")?;
        let mut pairs = vec![];
        for pair in gravity["pairs"].as_array().context("gravity pairs")? {
            let from = endpoint(&pair["from"])?;
            let to = endpoint(&pair["to"])?;
            let mass = pair["mass"].as_f64().context("mass")?;
            ensure!(from != to && mass.is_finite() && mass > 0.0, "invalid pair");
            pairs.push(json!({"from":from,"to":to,"mass":mass}));
        }
        result["gravity"] = json!({"at":at,"pairs":pairs});
    }
    Ok(result)
}

fn snapshot(board: &Board, headers: &HeaderMap) -> Result<Value> {
    let alias = project_id(headers)?;
    let grant = board
        .aliases
        .lock()
        .map_err(|_| anyhow::anyhow!("alias"))?
        .get(alias)
        .cloned()
        .context("unknown alias")?;
    let page = traffic::approved(&board.library, &grant, alias, headers)?;
    anonymous(alias, &page)
}

async fn read(load: impl FnOnce() -> Result<Value> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(load).await {
        Ok(Ok(value)) => Json(value).into_response(),
        // Library and SQL errors can contain paths, IDs or user input.
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unavailable"})),
        )
            .into_response(),
    }
}

fn document(fps: Option<u8>) -> Cow<'static, str> {
    const PAGE: &str = include_str!("../ui/board.html");
    match fps {
        None => Cow::Borrowed(PAGE),
        Some(value) => {
            Cow::Owned(PAGE.replacen("<body ", &format!("<body data-fps=\"{value}\" "), 1))
        }
    }
}

pub(super) fn site(
    host: String,
    key: &str,
    opener: Option<String>,
    library: Arc<Library>,
    directories: Arc<Mutex<Directories>>,
    events: watch::Receiver<bool>,
    fps: Option<u8>,
) -> Router {
    let board = Board {
        host,
        auth: format!("Bearer {key}"),
        opener,
        library,
        directories,
        events,
        aliases: Arc::new(Mutex::new(HashMap::new())),
    };
    const JS: [(header::HeaderName, &str); 1] =
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")];
    Router::new()
        .route("/", get(move || async move { Html(document(fps)) }))
        .route(
            "/board.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/board.css"),
                )
            }),
        )
        .route(
            "/board.js",
            get(|| async { (JS, include_str!("../ui/board.js")) }),
        )
        .route(
            "/particles.js",
            get(|| async { (JS, include_str!("../ui/particles.js")) }),
        )
        .route(
            "/relations.js",
            get(|| async { (JS, include_str!("../ui/relations.js")) }),
        )
        .route(
            "/api/events",
            get(|State(b): State<Board>| async move { event_stream(b.events) }),
        )
        .route(
            "/api/board",
            get(|State(b): State<Board>| async move { read(move || directory(&b)).await }),
        )
        .route(
            "/api/board/traffic",
            get(|State(b): State<Board>, h: HeaderMap| async move {
                read(move || snapshot(&b, &h)).await
            }),
        )
        .layer(middleware::from_fn_with_state(board.clone(), secure))
        .with_state(board)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_fps_preserves_default_document_and_connection_state() {
        let original = include_str!("../ui/board.html");
        assert_eq!(document(None), original);
        for fps in [1, 60, 120] {
            let page = document(Some(fps));
            let attr = format!(" data-fps=\"{fps}\"");
            assert!(page.contains(&format!("<body{attr} data-state=")));
            assert_eq!(page.replacen(&attr, "", 1), original);
        }
    }

    #[test]
    fn board_gravity_remaps_known_roles_and_omits_private_fields() -> Result<()> {
        let mut page = json!({
            "generation":"epoch","reset":true,"more":false,"cursor":123,
            "members":[{"role":"private-a"},{"role":"private-b"}],"messages":[],
            "gravity":{"at":1234,"address":"private","pairs":[
                {"from":"operator","to":"private-a","mass":2.5,"extra":"private"},
                {"from":"private-a","to":"private-b","mass":0.9}
            ]}
        });
        let snapshot = anonymous("public", &page)?;
        assert_eq!(
            snapshot["gravity"],
            json!({"at":1234,"pairs":[
                {"from":"operator","to":"r0","mass":2.5},
                {"from":"r0","to":"r1","mass":0.9}
            ]})
        );
        assert!(!snapshot.to_string().contains("private"));
        page["reset"] = json!(false);
        assert!(anonymous("public", &page)?.get("gravity").is_none());
        page["reset"] = json!(true);
        for invalid in [
            json!({"from":"retired","to":"private-a","mass":1.0}),
            json!({"from":"private-a","to":"private-a","mass":1.0}),
            json!({"from":"private-a","to":"private-b","mass":"private"}),
        ] {
            page["gravity"]["pairs"][0] = invalid;
            assert!(anonymous("public", &page).is_err());
        }
        Ok(())
    }

    #[test]
    fn board_roster_and_edges_are_rebuilt_from_a_closed_field_list() -> Result<()> {
        let mut page = json!({
            "project_id":"private","generation":"epoch","cursor":19,"more":true,"reset":false,
            "path":"private","config":"private",
            "members":[
                {"role":"developer","title":"组长","address":"private"},
                {"role":"coordinator","title":"团队负责人","binding_token":"private"}
            ],
            "messages":[
                {"seq":18,"ts":5,"from":"operator","to":"developer","route":"stored","body":"private"},
                {"seq":19,"ts":6,"from":"developer","to":"coordinator","route":"team_failed","id":"private"}
            ]
        });
        assert_eq!(
            anonymous("public", &page)?,
            json!({
                "project_id":"public","generation":"epoch","cursor":19,"more":true,"reset":false,
                "members":[{"role":"r0","lead":false},{"role":"r1","lead":true}],
                "messages":[
                    {"seq":18,"ts":5,"from":"operator","to":"r0","fail":false},
                    {"seq":19,"ts":6,"from":"r0","to":"r1","fail":true}
                ]
            })
        );
        page["updates"] = json!([{"seq":17,"route":"delivery_unknown","role":"private"},{"seq":18,"route":"read","body":"private"}]);
        let correction = anonymous("public", &page)?;
        assert_eq!(
            correction["updates"],
            json!([{"seq":17,"fail":true},{"seq":18,"fail":false}])
        );
        assert!(!correction.to_string().contains("private"));
        page["messages"][0]["from"] = json!("retired");
        assert!(anonymous("public", &page).is_err());
        page["messages"] = json!([]);
        page["members"][0]["role"] = json!("lead");
        assert_eq!(anonymous("public", &page)?["members"][0]["lead"], true);
        for reserved in ["operator", "coordinator"] {
            page["members"][0]["role"] = json!(reserved);
            assert!(anonymous("public", &page).is_err());
        }
        Ok(())
    }
}
