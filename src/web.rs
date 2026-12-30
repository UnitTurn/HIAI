//! Embedded loopback team console. No external content, shell or general file API.
use crate::{
    cli, delivery,
    projects::{Change, Library},
    store::Store,
    team, team_registry as roster,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    convert::Infallible,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, Semaphore, watch};
use uuid::Uuid;

#[path = "board.rs"]
mod board;
mod collab_api;
mod coord_api;
mod task_api;
#[path = "traffic.rs"]
mod traffic;

#[derive(Clone)]
struct Panel {
    library: Arc<Library>,
    meter_updates: watch::Sender<()>,
    daemon: Option<Arc<Notify>>,
    host: String,
    auth: String,
    board_url: String,
    picker: Arc<Semaphore>,
    directories: Arc<Mutex<Directories>>,
    events: watch::Sender<bool>,
    stop: Arc<Notify>,
}

struct Directories {
    watcher: RecommendedWatcher,
    active: HashSet<PathBuf>,
    writers: Option<Arc<Mutex<HashSet<Uuid>>>>,
}

impl Directories {
    fn sync(&mut self, mut paths: HashSet<PathBuf>) -> usize {
        // Watch only the existing host lock directory. A change is a hint
        // to refresh, never proof that the thread belongs to this project.
        if let Some(writers) = &self.writers
            && let Some(dir) = crate::codex_presence::writer_directory()
        {
            let mut ids = HashSet::new();
            for path in paths.iter().filter(|p| p.ends_with(".hiai")) {
                if let Some(root) = path.parent()
                    && let Ok(db) = Store::inspect(root)
                    && let Ok(pins) = crate::native_roles::pins(&db.conn)
                {
                    ids.extend(
                        pins.into_iter()
                            .filter(|p| p.peer.host == crate::identity::Host::Codex)
                            .map(|p| p.peer.id),
                    );
                }
            }
            if !ids.is_empty() {
                paths.insert(dir);
            }
            if let Ok(mut previous) = writers.lock() {
                *previous = ids;
            }
        }
        for old in self.active.difference(&paths) {
            let _ = self.watcher.unwatch(old);
        }
        let mut failed = 0;
        self.active = paths
            .into_iter()
            .filter(|p| {
                let ok = self.active.contains(p)
                    || self.watcher.watch(p, RecursiveMode::NonRecursive).is_ok();
                if !ok {
                    failed += 1
                }
                ok
            })
            .collect();
        failed
    }
}

fn project_id(headers: &HeaderMap) -> Result<&str> {
    headers
        .get("x-hiai-project")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .context("请从项目库选择项目")
}

fn allow(headers: &HeaderMap, method: &Method, path: &str, host: &str, auth: &str) -> bool {
    let origin = format!("http://{host}");
    if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(host) {
        return false;
    }
    if let Some(value) = headers.get(header::ORIGIN) {
        if value.as_bytes() != origin.as_bytes() {
            return false;
        }
    } else if method == Method::POST {
        return false;
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin" && v != "none")
    {
        return false;
    }
    if path.starts_with("/api/")
        && !headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes() == auth.as_bytes())
    {
        return false;
    }
    true
}
async fn secure(State(s): State<Panel>, req: Request, next: Next) -> Response {
    if !allow(
        req.headers(),
        req.method(),
        req.uri().path(),
        &s.host,
        &s.auth,
    ) {
        return (
            StatusCode::FORBIDDEN,
            "HIAI: open the URL printed by this instance.",
        )
            .into_response();
    }
    harden(next.run(req).await)
}

fn harden(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; connect-src 'self'; img-src 'self' data:"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

// Preserve only the file's declarative fields for visual editor round trips.
// The runtime capability overlay must never be serialized into team.toml.
fn editor_declarations(spec: &mut Value, source: &toml::Value) {
    let Some(entries) = source.get("members").and_then(toml::Value::as_array) else {
        return;
    };
    let Some(members) = spec.get_mut("members").and_then(Value::as_array_mut) else {
        return;
    };
    for member in members {
        let Some(entry) = entries
            .iter()
            .find(|e| e.get("role").and_then(toml::Value::as_str) == member["role"].as_str())
        else {
            continue;
        };
        for key in ["skills", "capacity"] {
            if let Some(value) = entry.get(key) {
                member["declaration"][key] = json!(value);
            }
        }
    }
}

fn state(db: &Store) -> Result<Value> {
    let file = team::config(&db.root)?;
    let mut info = match team::status(db) {
        Ok(s) if s["state"] == "empty" => {
            let sample = roster::parse(team::SAMPLE)?;
            json!({"state":"empty","name":sample.name,"members":sample.members})
        }
        Ok(v) => v,
        Err(e) => json!({"state":"invalid","name":"配置待修正","members":[],"error":e.to_string()}),
    };
    if info["state"] != "invalid"
        && let Some(text) = file.as_deref()
    {
        let source: toml::Value = toml::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|_| anyhow::anyhow!("团队配置已变化，请刷新后再编辑"))?;
        editor_declarations(&mut info, &source);
    }
    let mut logs = vec![];
    let mut messages = vec![];
    if let Some(operator) = team::operator_id(db)? {
        let mut events = db.conn.prepare(
            "SELECT ts,kind,role,detail FROM hiai_team_events ORDER BY id DESC LIMIT 80",
        )?;
        logs=events.query_map([],|r|Ok(json!({"time":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,"role":r.get::<_,Option<String>>(2)?,"text":r.get::<_,String>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        // Only operator conversations and relay legs explicitly requested by that
        // operator are visible. Never expose unrelated native chat bodies.
        // A pre-existing native conversation can have unrelated history.
        // Only workbench mail sent since this binding (including its parent)
        // may be attributed to the new role.
        let native = if crate::native_roles::installed(&db.conn)? {
            "UNION ALL SELECT address,role,after_seq FROM hiai_native_roles"
        } else {
            ""
        };
        let (intent_fields, intent_join) = if crate::intent::installed(&db.conn)? {
            (
                "i.kind,coalesce(i.silent,0)",
                "LEFT JOIN hiai_message_kinds i ON i.message_id=m.id",
            )
        } else {
            ("NULL,0", "")
        };
        let sql=format!(
           "WITH participants AS (SELECT address,role,0 AS after_seq FROM hiai_team_bindings WHERE active=1 {native})
            SELECT m.id,m.created,coalesce(a.role,'operator'),coalesce(b.role,'operator'),m.body,m.route,m.parent,j.error,m.read_at,{intent_fields}
              FROM messages m
              {intent_join}
              LEFT JOIN messages parent ON parent.id=m.parent
              LEFT JOIN participants a ON a.address=m.sender AND coalesce(parent.seq,m.seq)>a.after_seq
              LEFT JOIN participants b ON b.address=m.dest AND coalesce(parent.seq,m.seq)>b.after_seq
              LEFT JOIN hiai_team_jobs j ON j.message_id=m.id
              WHERE (m.sender=?1 AND b.address IS NOT NULL)
                 OR (m.dest=?1 AND a.address IS NOT NULL)
                 OR (a.address IS NOT NULL AND b.address IS NOT NULL AND EXISTS
                     (SELECT 1 FROM hiai_team_relays r WHERE r.initiator=?1 AND r.message_id IN (m.id,m.parent)))
              ORDER BY m.seq DESC LIMIT 100");
        let mut statement = db.conn.prepare(&sql)?;
        messages=statement.query_map(params![operator.to_string()], |r|Ok(json!({
           "id":r.get::<_,String>(0)?,"time":r.get::<_,i64>(1)?,"from":r.get::<_,String>(2)?,
           "to":r.get::<_,String>(3)?,"body":r.get::<_,String>(4)?,"route":r.get::<_,String>(5)?,
           "parent":r.get::<_,Option<String>>(6)?,"error":r.get::<_,Option<String>>(7)?,
           "read_at":r.get::<_,Option<i64>>(8)?,"kind":r.get::<_,Option<crate::intent::Kind>>(9)?,
           "silent":r.get::<_,bool>(10)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        messages.reverse();
        // A changed manifest must not relabel a former member's conversation.
        if info["state"] != "ready" {
            messages.clear();
        } else {
            // Only enrich rows already authorized for this operator. Never
            // traverse a batch to discover other conversations.
            crate::direct::annotate(db, &mut messages).context("无法读取本项目投递状态")?;
        }
    }
    Ok(
        json!({"team":info,"config":file,"template":team::SAMPLE,"writing_template":crate::projects::WRITING,"events":logs,"messages":messages,
        "project":db.root.file_name().and_then(|s|s.to_str()).unwrap_or("HIAI"),"version":env!("CARGO_PKG_VERSION")}),
    )
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Bind {
        role: String,
        address: String,
        revision: Option<String>,
        token: Option<String>,
        config: String,
    },
    Unbind {
        role: String,
        revision: Option<String>,
        token: String,
        config: String,
    },
    Save {
        before: Option<String>,
        text: String,
        #[serde(default)]
        selections: Vec<crate::native_roles::Selection>,
        revision: Option<String>,
    },
    ConfirmDesktop {
        role: String,
        token: String,
    },
    ResetDesktop {
        role: String,
        token: String,
    },
    OpenDesktop {
        role: String,
        address: String,
    },
    CheckDesktopProject {
        role: String,
        address: String,
        #[serde(default)]
        sync_sidebar: bool,
    },
    Validate {
        text: String,
    },
    Up {
        config: String,
        revision: Option<String>,
        #[serde(default)]
        verify: bool,
        #[serde(default)]
        fresh: bool,
        #[serde(default)]
        replace: Option<String>,
    },
    Down {
        revision: String,
    },
    Send {
        role: String,
        body: String,
        revision: String,
        key: String,
        #[serde(default)]
        kind: Option<crate::intent::Kind>,
        #[serde(default)]
        silent: bool,
        #[serde(default)]
        notify: bool,
    },
    Relay {
        role: String,
        to: String,
        body: String,
        revision: String,
        key: String,
    },
}

fn check_send(db: &Store, role: &str, revision: &str, body: &str) -> Result<crate::identity::Peer> {
    ensure!(
        !body.trim().is_empty() && body.len() <= 12000 && body != "-" && !body.contains('\0'),
        "消息为空、含非法字符或过长"
    );
    let (_, rev) = team::require_active(db)?;
    ensure!(rev == revision, "团队已切换，请刷新后重新发送");
    team::lookup(db, role)
}

fn execute(root: &Path, action: Action) -> Result<Value> {
    let mut db = Store::open_registered(root)?;
    let timeout = Duration::from_secs(180);
    match action {
        Action::Bind {
            role,
            address,
            revision,
            token,
            config,
        } => {
            let expected = crate::native_roles::Expected {
                config: &config,
                revision: revision.as_deref(),
                token: token.as_deref(),
            };
            crate::native_roles::change(&mut db, &role, Some(address.parse()?), Some(expected))
        }
        Action::Unbind {
            role,
            revision,
            token,
            config,
        } => {
            let expected = crate::native_roles::Expected {
                config: &config,
                revision: revision.as_deref(),
                token: Some(&token),
            };
            crate::native_roles::change(&mut db, &role, None, Some(expected))
        }
        Action::Validate { text } => {
            let spec = roster::parse(&text)?;
            let mut value = serde_json::to_value(&spec)?;
            // The serialized team signature deliberately omits the managed
            // default. An explicit source-editor choice must still round-trip.
            let source: toml::Value = toml::from_str(text.trim_start_matches('\u{feff}'))?;
            editor_declarations(&mut value, &source);
            if let Some(entries) = source.get("members").and_then(toml::Value::as_array) {
                for (i, entry) in entries.iter().enumerate() {
                    if entry.get("mode").is_some() {
                        value["members"][i]["provision"] = json!(spec.members[i].provision)
                    }
                }
            }
            Ok(json!({"spec":value}))
        }
        Action::ConfirmDesktop { role, token } => crate::desktop::confirm(&db, &role, &token),
        Action::ResetDesktop { role, token } => crate::desktop::reset(&db, &role, &token),
        Action::OpenDesktop { role, address } => crate::desktop::reopen(&db, &role, &address),
        Action::CheckDesktopProject {
            role,
            address,
            sync_sidebar,
        } => crate::desktop::check_project(&db, &role, &address, sync_sidebar),
        Action::Save {
            before,
            text,
            selections,
            revision,
        } => {
            let _guard = team::gate(root, true)?;
            let spec = crate::native_roles::save_plan(
                &mut db,
                before.as_deref(),
                &text,
                revision.as_deref(),
                &selections,
            )?;
            Ok(json!({"spec":spec}))
        }
        Action::Up {
            config,
            revision,
            verify,
            fresh,
            replace,
        } => team::start_impl(
            &db,
            Some(team::Expected::Panel {
                config: &config,
                revision: revision.as_deref(),
            }),
            timeout,
            verify,
            fresh,
            replace.as_deref(),
            None,
        ),
        Action::Down { revision } => team::stop_at(&db, Some(&revision)),
        Action::Send {
            role,
            body,
            revision,
            key,
            kind,
            silent,
            notify,
        } => {
            let _guard = team::gate(root, false)?;
            let dest = check_send(&db, &role, &revision, &body)?;
            let who = team::operator_id(&db)?.context("没有当前团队")?;
            let key = format!("ui-{}", Uuid::parse_str(&key)?);
            let msg = cli::Text {
                text: body,
                key: Some(key),
                no_push: false,
                kind,
                silent,
                notify,
            };
            let native = !team::managed(&db, dest)?;
            let (_, quiet) = msg.policy(false)?;
            let wait = if native || quiet {
                0
            } else {
                timeout.as_secs()
            };
            let value = cli::send(&mut db, who, dest, msg, None, wait, None)?;
            ensure!(
                native || quiet || value["state"] == "replied",
                "{}",
                value["warning"].as_str().unwrap_or("未收到回复")
            );
            Ok(
                json!({"id":value["id"],"native":native,"duplicate":value["duplicate"],
                "route":value["route"],"warning":value["warning"],
                "kind":value["kind"],"silent":value["silent"]}),
            )
        }
        Action::Relay {
            role,
            to,
            body,
            revision,
            key,
        } => {
            let _guard = team::gate(root, false)?;
            check_send(&db, &role, &revision, &body)?;
            let op = team::operator_id(&db)?.context("没有当前团队")?;
            let key = format!("ui-relay-{}", Uuid::parse_str(&key)?);
            delivery::relay(&mut db, op, &role, &to, &body, timeout, Some(&key))
        }
    }
}

fn response(value: Result<Value>) -> Response {
    match value {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string().chars().take(360).collect::<String>()})),
        )
            .into_response(),
    }
}
async fn catalog(State(p): State<Panel>) -> Response {
    response(
        tokio::task::spawn_blocking(move || {
            // Serialize discovery with subscription replacement. An older tab
            // must not unwatch a project registered while its catalog was loading.
            let mut directories = p
                .directories
                .lock()
                .map_err(|_| anyhow::anyhow!("无法更新项目监听"))?;
            let (mut value, roots) = p.library.catalog()?;
            let missed = directories.sync(roots);
            drop(directories);
            let preview=|text:&str|->Result<Value>{
                let members=roster::parse(text)?.members.into_iter().map(|m|
                    json!({"role":m.role,"title":m.title,"harness":m.harness})
                ).collect::<Vec<_>>();
                Ok(json!({"members":members}))
            };
            value["presets"]=json!({"development":preview(team::SAMPLE)?,"writing":preview(crate::projects::WRITING)?});
            value["watch_errors"] = json!(missed);
            if p.daemon.is_some(){
                value["daemon"]=crate::daemon::panel_status();
            }
            Ok(value)
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("无法读取项目库"))),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DaemonRequest {
    op: crate::daemon::Operation,
}

async fn daemon_action(State(p): State<Panel>, Json(action): Json<DaemonRequest>) -> Response {
    let Some(changed) = p.daemon else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let tx = p.events.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let result = crate::daemon::manage(action.op);
        // A user can launch the manager before the very first enrollment.
        if let Ok(mut dirs) = p.directories.lock()
            && let Ok(roots) = p.library.watch_paths()
        {
            dirs.sync(roots);
        }
        changed.notify_one();
        result
    })
    .await;
    invalidate(&tx);
    response(outcome.unwrap_or_else(|_| Err(anyhow::anyhow!("后台操作未完成"))))
}

async fn details(State(p): State<Panel>, headers: HeaderMap) -> Response {
    response(
        tokio::task::spawn_blocking(move || p.library.details(project_id(&headers)?))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("无法读取项目详情"))),
    )
}

async fn manage(State(p): State<Panel>, Json(change): Json<Change>) -> Response {
    response(
        tokio::task::spawn_blocking(move || {
            let _picker = if matches!(change, Change::Pick) {
                Some(p.picker.try_acquire().context("目录选择窗口已打开")?)
            } else {
                None
            };
            let altered = matches!(
                change,
                Change::Create { .. } | Change::Attach { .. } | Change::Detach { .. }
            );
            let result = p.library.change(change);
            if altered {
                if let Ok(mut dirs) = p.directories.lock()
                    && let Ok(roots) = p.library.watch_paths()
                {
                    dirs.sync(roots);
                }
                invalidate(&p.events);
            }
            result
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("项目操作未完成"))),
    )
}

async fn snapshot(State(p): State<Panel>, headers: HeaderMap) -> Response {
    let res = tokio::task::spawn_blocking(move || {
        let id = if headers.contains_key("x-hiai-project") {
            project_id(&headers)?
        } else {
            p.library.default_id().context("请从项目库选择项目")?
        };
        let root = p.library.resolve(id)?;
        let db = Store::inspect(&root)?;
        // Bindings, individual receipts and delivery shape must agree.
        let _snapshot = db.conn.unchecked_transaction()?;
        let mut v = state(&db)?;
        ensure!(p.library.resolve(id)? == root, "项目登记已变化");
        v["busy"] = json!(p.library.is_busy(&root));
        v["project_id"] = json!(id);
        Ok(v)
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("无法获取团队状态")));
    response(res)
}
async fn stats(State(p): State<Panel>, headers: HeaderMap) -> Response {
    let res = tokio::task::spawn_blocking(move || {
        let id = project_id(&headers)?;
        let root = p.library.resolve(id)?;
        let db = Store::inspect(&root)?;
        let mut v = crate::stats::report(&db, None)?;
        ensure!(p.library.resolve(id)? == root, "项目授权已变化");
        v["project_id"] = json!(id);
        Ok(v)
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("无法读取通信统计")));
    response(res)
}

async fn usage(State(p): State<Panel>, headers: HeaderMap) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let id = project_id(&headers)?;
        let root = p.library.resolve(id)?;
        let hours = headers
            .get("x-hiai-hours")
            .map(|h| h.to_str()?.parse::<u64>().map_err(anyhow::Error::from))
            .transpose()?;
        let mut v = crate::meter::report(&root, hours)?;
        ensure!(p.library.resolve(id)? == root, "登记已变化");
        v["project_id"] = json!(id);
        Ok::<_, anyhow::Error>(v)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"无法读取桌面用量，请检查项目登记、团队状态与本机费率文件。"})),
        )
            .into_response(),
    }
}

async fn perform(
    State(p): State<Panel>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Response {
    let sender = p.events.clone();
    let res = tokio::task::spawn_blocking(move || {
        let id = project_id(&headers)?;
        let root = p.library.resolve(id)?;
        let guard = p.library.operation(&root)?;
        ensure!(p.library.resolve(id)? == root, "项目已变更，请刷新");
        invalidate(&sender);
        let r = execute(&root, action);
        drop(guard);
        invalidate(&sender);
        r
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("操作未完成")));
    response(res)
}
async fn stream(State(p): State<Panel>) -> Response {
    event_stream_with_meter(p.events.subscribe(), Some(p.meter_updates.subscribe()))
}

// Shut down both event streams permanently, even if an operation or watcher
// happens to signal one last update after the close request.
fn invalidate(events: &watch::Sender<bool>) {
    events.send_if_modified(|closed| !*closed);
}

fn event_stream(rx: watch::Receiver<bool>) -> Response {
    event_stream_with_meter(rx, None)
}
fn event_stream_with_meter(
    mut rx: watch::Receiver<bool>,
    mut meter: Option<watch::Receiver<()>>,
) -> Response {
    let stream = async_stream::stream! {
        if *rx.borrow_and_update() {return}
        yield Ok::<_,Infallible>("data: ready\n\n");
        loop{
            // Do not wake the anonymous board or reload project mail for a
            // metering event. Only the authenticated panel has this receiver.
            let usage = async {
                match &mut meter {
                    Some(updates)=>updates.changed().await,
                    None=>std::future::pending().await,
                }
            };
            let update=tokio::select!{
                biased;
                value=rx.changed()=>{
                    if value.is_err() || *rx.borrow_and_update() {break}
                    "data: update\n\n"
                },
                value=usage=>{
                    if value.is_err() || *rx.borrow() {break}
                    "data: usage\n\n"
                }
            };
            yield Ok(update);
        }
    };
    Response::builder()
        .header("Content-Type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}
async fn stop(State(p): State<Panel>) -> Response {
    p.stop.notify_one();
    Json(json!({"closed":true})).into_response()
}

fn open(url: &str) -> Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler")
            .creation_flags(0x08000000);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(url).spawn()?;
    Ok(())
}
fn site(panel: Panel) -> Router {
    Router::new()
        .route(
            "/coord.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/coord.js"),
                )
            }),
        )
        .route(
            "/coord.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/coord.css"),
                )
            }),
        )
        .route(
            "/collab.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/collab.js"),
                )
            }),
        )
        .route(
            "/collab.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/collab.css"),
                )
            }),
        )
        .route(
            "/tasks.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/tasks.js"),
                )
            }),
        )
        .route(
            "/tasks.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/tasks.css"),
                )
            }),
        )
        .route(
            "/workload.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/workload.js"),
                )
            }),
        )
        .route(
            "/workload.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/workload.css"),
                )
            }),
        )
        .route(
            "/usage.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/usage.js"),
                )
            }),
        )
        .route(
            "/usage.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/usage.css"),
                )
            }),
        )
        .route(
            "/",
            get(|| async { axum::response::Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/app.js"),
                )
            }),
        )
        .route(
            "/comms.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/comms.js"),
                )
            }),
        )
        .route(
            "/comms.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/comms.css"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/style.css"),
                )
            }),
        )
        .route(
            "/sessions.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/sessions.js"),
                )
            }),
        )
        .route(
            "/sessions.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/sessions.css"),
                )
            }),
        )
        .route(
            "/bindings.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/bindings.js"),
                )
            }),
        )
        .route(
            "/projects.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/projects.js"),
                )
            }),
        )
        .route(
            "/projects.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/projects.css"),
                )
            }),
        )
        .route(
            "/particles.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/particles.js"),
                )
            }),
        )
        .route(
            "/gravity.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/gravity.js"),
                )
            }),
        )
        .route(
            "/gravity.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/gravity.css"),
                )
            }),
        )
        .route(
            "/relations.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../ui/relations.js"),
                )
            }),
        )
        .route("/api/projects", get(catalog))
        .route("/api/daemon", post(daemon_action))
        .route("/api/project", post(manage))
        .route("/api/details", get(details))
        .route("/api/state", get(snapshot))
        .route("/api/tasks", get(task_api::read).post(task_api::write))
        .route("/api/coord", get(coord_api::read).post(coord_api::write))
        .route(
            "/api/capabilities",
            get(collab_api::cards).post(collab_api::card_action),
        )
        .route(
            "/api/discuss",
            get(collab_api::groups).post(collab_api::group_action),
        )
        .route("/api/stats", get(stats))
        .route("/api/usage", get(usage))
        .route("/api/traffic", get(traffic::snapshot))
        .route(
            "/api/board-link",
            get(|State(p): State<Panel>| async move { Json(json!({"url":p.board_url})) }),
        )
        .route("/api/events", get(stream))
        .route("/api/action", post(perform))
        .route("/api/stop", post(stop))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(panel.clone(), secure))
        .with_state(panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_api_requires_host_secret_and_same_origin_for_actions() {
        let mut headers = HeaderMap::new();
        let host = "127.0.0.1:48165";
        let key = "Bearer test";
        let method = |h: &HeaderMap, m: Method| allow(h, &m, "/api/action", host, key);
        headers.insert(header::HOST, HeaderValue::from_static(host));
        assert!(!method(&headers, Method::GET));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static(key));
        assert!(method(&headers, Method::GET));
        assert!(!method(&headers, Method::POST));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:48165"),
        );
        assert!(method(&headers, Method::POST));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!method(&headers, Method::POST));
        headers.remove("sec-fetch-site");
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://other.example"),
        );
        assert!(!method(&headers, Method::POST));
        headers.remove(header::ORIGIN);
        headers.insert(
            header::HOST,
            HeaderValue::from_static("other.example:48165"),
        );
        assert!(!method(&headers, Method::GET));
    }

    #[test]
    fn editor_conflicts_and_invalid_configs_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap();
        team::bootstrap(&db).unwrap();
        let preview = state(&db).unwrap();
        assert_eq!(preview["team"]["state"], "empty");
        assert!(!dir.path().join("team.toml").exists());
        let save = |before: Option<&str>, text: &str| {
            execute(
                &db.root,
                Action::Save {
                    before: before.map(str::to_owned),
                    text: text.to_owned(),
                    revision: None,
                    selections: vec![],
                },
            )
        };
        save(None, team::SAMPLE).unwrap();
        assert!(save(None, team::SAMPLE).is_err());
        assert!(save(Some(team::SAMPLE), "version=999").is_err());
        assert_eq!(
            team::config(&db.root).unwrap().as_deref(),
            Some(team::SAMPLE)
        );
    }
}

pub fn serve(root: Option<&Path>, port: u16, launch: bool) -> Result<Value> {
    serve_local(root, port, launch, false, None, None)
}

/// A standalone background server has no management listener or credential.
pub fn serve_board(port: u16, launch: bool, key: Option<String>, fps: Option<u8>) -> Result<Value> {
    ensure!(
        fps.is_none_or(|value| (1..=120).contains(&value)),
        "看板帧率应在 1 到 120 之间"
    );
    if let Some(key) = &key {
        ensure!(
            port != 0
                && (32..=128).contains(&key.len())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "无效的只读看板凭据"
        );
    }
    serve_local(None, port, launch, true, key, fps)
}

fn serve_local(
    root: Option<&Path>,
    port: u16,
    launch: bool,
    board_only: bool,
    key: Option<String>,
    fps: Option<u8>,
) -> Result<Value> {
    let monitor_global = !board_only && root.is_none();
    let daemon_changed = Arc::new(Notify::new());
    let daemon_signal = daemon_changed.clone();
    let recovery = crate::recovery::Signals::default();
    let recovery_signal = recovery.clone();
    let health_changed = Arc::new(Notify::new());
    let health_signal = health_changed.clone();
    let library = Arc::new(Library::new(root)?);
    let (events, _) = watch::channel(false);
    let tx = events.clone();
    let (meter_updates, _) = watch::channel(());
    let meter_signal = meter_updates.clone();
    let writers = (!board_only).then(|| Arc::new(Mutex::new(HashSet::<Uuid>::new())));
    let subscribed = writers.clone();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|e| {
            if !board_only
                && !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| p.ends_with(".hiai/usage.pulse"))
            {
                meter_signal.send_replace(());
            }
            if monitor_global && !matches!(e.kind, notify::EventKind::Access(_)) {
                for path in &e.paths {
                    recovery_signal.changed(path);
                    if path.ends_with("daemon.pulse") {
                        daemon_signal.notify_one();
                    }
                }
            }
            if monitor_global
                && !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| {
                    p.ends_with(".hiai-user/projects/health.pulse")
                        || p.ends_with(".hiai-user/health.pulse")
                })
            {
                health_signal.notify_one();
            }
            !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| {
                    p.ends_with("team.pulse")
                        || (monitor_global && p.ends_with("daemon.pulse"))
                        || p.ends_with("traffic.pulse")
                        || (p.extension().is_some_and(|s| s == "lock")
                            && p.parent()
                                .is_some_and(|d| d.ends_with("thread-writer-locks"))
                            && p.file_stem()
                                .and_then(|s| s.to_str())
                                .and_then(|s| Uuid::parse_str(s).ok())
                                .is_some_and(|id| {
                                    subscribed.as_ref().is_some_and(|l| {
                                        l.lock().is_ok_and(|set| set.contains(&id))
                                    })
                                }))
                        || p.ends_with("team.toml")
                        || p.ends_with("global-id")
                        || p.ends_with(".hiai-user/projects")
                        || ((p.ends_with("grants.pulse")
                            || p.extension().is_some_and(|ext| ext == "json"))
                            && p.parent()
                                .is_some_and(|d| d.ends_with(".hiai-user/projects")))
                })
        }) {
            invalidate(&tx);
        }
    })?;
    let mut directories = Directories {
        watcher,
        active: HashSet::new(),
        writers,
    };
    directories.sync(library.watch_paths()?);
    if board_only && directories.active.is_empty() {
        eprintln!("尚无可监听的项目目录。首次登记团队后请重新启动看板。");
    }
    let directories = Arc::new(Mutex::new(directories));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let host = listener.local_addr()?.to_string();
            let extra = if board_only {
                None
            } else {
                Some(tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?)
            };
            let board_host = extra
                .as_ref()
                .unwrap_or(&listener)
                .local_addr()?
                .to_string();
            if monitor_global && let Some(board) = extra.as_ref() {
                let ports = crate::health::Ports {
                    ui: listener.local_addr()?.port(),
                    board: board.local_addr()?.port(),
                };
                let recheck = health_changed.clone();
                let change = daemon_changed.clone();
                let resume = recovery.clone();
                tokio::spawn(async move {
                    let mut registration = None;
                    let mut last_owner = None;
                    loop {
                        let owned = crate::daemon::running();
                        if owned && registration.is_none() {
                            registration = crate::daemon::advertise(ports).ok();
                        } else if !owned {
                            registration = None;
                        }
                        if last_owner.is_some_and(|last| last != owned) {
                            recheck.notify_one();
                            if !owned {
                                resume.refresh();
                            }
                        }
                        last_owner = Some(owned);
                        change.notified().await;
                    }
                });
                let watched = Arc::downgrade(&directories);
                let scoped = library.clone();
                recovery.start(library.clone(), move || {
                    if let Some(dirs) = watched.upgrade()
                        && let Ok(mut dirs) = dirs.lock()
                        && let Ok(paths) = scoped.watch_paths()
                    {
                        dirs.sync(paths);
                    }
                });
                crate::health::start(ports, health_changed);
            }
            let board_key = key.unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            let board_url = format!("http://{board_host}/#{board_key}");
            let board = board::site(
                board_host,
                &board_key,
                extra.as_ref().map(|_| format!("http://{host}")),
                library.clone(),
                directories.clone(),
                events.subscribe(),
                fps,
            );
            let done = Arc::new(Notify::new());
            let mut companion = None;
            let (url, router) = if let Some(second) = extra {
                let mut shutdown = events.subscribe();
                companion = Some(tokio::spawn(async move {
                    axum::serve(second, board)
                        .with_graceful_shutdown(async move {
                            let _ = shutdown.wait_for(|closed| *closed).await;
                        })
                        .await
                }));
                let key = Uuid::new_v4().simple().to_string();
                let url = format!("http://{host}/#{key}");
                let panel = Panel {
                    library,
                    meter_updates,
                    daemon: monitor_global.then_some(daemon_changed),
                    host,
                    board_url,
                    auth: format!("Bearer {key}"),
                    picker: Arc::new(Semaphore::new(1)),
                    directories,
                    events: events.clone(),
                    stop: done.clone(),
                };
                (url, site(panel))
            } else {
                (board_url, board)
            };
            let signal = done.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                signal.notify_one()
            });
            println!("{url}");
            std::io::stdout().flush()?;
            if launch && open(&url).is_err() {
                eprintln!("请在本机浏览器打开上方地址。")
            }
            let end = events.clone();
            let result = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    done.notified().await;
                    end.send_replace(true);
                })
                .await;
            // Also end the paired board if the management listener fails.
            events.send_replace(true);
            if let Some(task) = companion {
                task.await??;
            }
            result?;
            Ok(json!({"closed":true}))
        })
}
