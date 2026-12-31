//! Local viewers share only a change signal. The board has no action routes.
use crate::{board, desktop, identity::Host, meter, routing, store::Store, worker, worktree};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response, Sse, sse::Event},
    routing::{get, post},
};
use notify::Watcher;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    fs,
    io::Write,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone)]
struct App {
    home: PathBuf,
    address: String,
    key: String,
    fps: Option<u8>,
    change: watch::Receiver<()>,
}
fn header<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default()
}
async fn guard(State(s): State<Arc<App>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    if header(h, "host") != s.address
        || h.contains_key("origin") && header(h, "origin") != format!("http://{}", s.address)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.uri().path().starts_with("/api/")
        && header(h, "authorization").strip_prefix("Bearer ") != Some(&s.key)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut r = next.run(req).await;
    let headers = r.headers_mut();
    headers.insert("cache-control", "no-store".parse().unwrap());
    headers.insert("referrer-policy", "no-referrer".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert("content-security-policy","default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'".parse().unwrap());
    r
}
fn router(s: Arc<App>) -> Router {
    let mut app = Router::new().route("/api/events", get(events));
    if let Some(fps) = s.fps {
        let html = include_str!("../ui/board.html")
            .replace("<body ", &format!("<body data-fps=\"{fps}\" "));
        app = app
            .route("/", get(move || async move { Html(html) }))
            .route("/api/board", get(roster))
            .route("/api/board/traffic", get(traffic));
        for (path, content) in [
            ("/board.js", include_str!("../ui/board.js")),
            ("/relations.js", include_str!("../ui/relations.js")),
            ("/particles.js", include_str!("../ui/particles.js")),
            ("/board.css", include_str!("../ui/board.css")),
        ] {
            app = asset(app, path, content);
        }
    } else {
        app = app
            .route(
                "/",
                get(|| async { Html(include_str!("../ui/index.html")) }),
            )
            .route("/api/state", get(state))
            .route("/api/patch/{id}", get(download))
            .route("/api/{action}", post(action));
        app = asset(app, "/app.js", include_str!("../ui/app.js"));
        app = asset(app, "/style.css", include_str!("../ui/style.css"));
    }
    app.layer(middleware::from_fn_with_state(s.clone(), guard))
        .with_state(s)
}
fn asset(app: Router<Arc<App>>, path: &str, content: &'static str) -> Router<Arc<App>> {
    let mime = if path.ends_with(".css") {
        "text/css"
    } else {
        "text/javascript"
    };
    app.route(
        path,
        get(move || async move { ([("content-type", mime)], content) }),
    )
}
async fn events(State(s): State<Arc<App>>) -> Response {
    let mut rx = s.change.clone();
    rx.borrow_and_update();
    let stream = async_stream::stream! {
        yield Ok::<_,Infallible>(Event::default().data("ready"));
        while rx.changed().await.is_ok(){
            yield Ok(Event::default().data("update"));
        }
    };
    Sse::new(stream)
        .keep_alive(Default::default())
        .into_response()
}
async fn query(s: Arc<App>, f: impl FnOnce(&Store) -> Result<Value> + Send + 'static) -> Response {
    let board = s.fps.is_some();
    match tokio::task::spawn_blocking(move || f(&Store::open(&s.home)?)).await {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) if !board => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":format!("{e:#}")})),
        )
            .into_response(),
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}
async fn roster(State(s): State<Arc<App>>) -> Response {
    query(s, board::list).await
}
async fn traffic(State(s): State<Arc<App>>, h: HeaderMap) -> Response {
    query(s, move |db| {
        board::traffic(
            db,
            header(&h, "x-hiai-project"),
            header(&h, "x-hiai-after").parse().unwrap_or_default(),
            header(&h, "x-hiai-generation"),
        )
    })
    .await
}
async fn download(State(s): State<Arc<App>>, Path(id): Path<Uuid>) -> Response {
    match tokio::task::spawn_blocking(move || worktree::bytes(&Store::open(&s.home)?, id)).await {
        Ok(Ok(bytes)) => (
            [
                ("content-type", "application/octet-stream"),
                ("content-disposition", "attachment"),
            ],
            bytes,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn state(State(s): State<Arc<App>>) -> Response {
    query(s, |db| {
        let mut v = db.roster()?;
        v["log"] = db.history(None)?;
        v["version"] = json!(env!("CARGO_PKG_VERSION"));
        Ok(v)
    })
    .await
}
async fn action(
    State(s): State<Arc<App>>,
    Path(op): Path<String>,
    Json(v): Json<Value>,
) -> Response {
    query(s, move |db| {
        let field = |k: &str| v[k].as_str().with_context(|| format!("缺少参数 {k}"));
        let id = || field("id")?.parse::<Uuid>().context("无效编号");
        let project = || db.resolve(Some(field("project")?));
        match op.as_str() {
            "init" => Ok(json!(db.register(
                FsPath::new(field("root")?),
                v["name"].as_str().filter(|s| !s.trim().is_empty())
            )?)),
            "bind" => desktop::bind(
                db,
                &project()?,
                field("name")?,
                Host::parse(field("host")?)?,
                Some(id()?),
            ),
            "unbind" => db.unbind(&project()?, field("name")?),
            "send" => desktop::send_as(
                db,
                v["project"].as_str(),
                field("to")?,
                field("body")?,
                "本机",
                Some(id()?),
            ),
            "run" => worker::run(
                db,
                &project()?,
                serde_json::from_value(v["request"].clone())?,
            ),
            "show" => db.show(id()?),
            "apply" => worktree::apply(db, id()?),
            "usage" => meter::usage(
                db,
                v["project"]
                    .as_str()
                    .map(|n| db.resolve(Some(n)))
                    .transpose()?
                    .as_ref(),
            ),
            _ => bail!("未知操作"),
        }
    })
    .await
}
fn key(home: &FsPath, permanent: Option<u16>) -> Result<String> {
    let fresh = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let Some(port) = permanent else {
        return Ok(fresh());
    };
    let path = home.join(format!("board-{port}.key"));
    if !path.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(home)?;
        tmp.write_all(fresh().as_bytes())?;
        tmp.persist_noclobber(&path)?;
    }
    routing::unique_file(&path)?;
    ensure!(path.metadata()?.len() == 64, "看板访问文件异常");
    let k = fs::read_to_string(path)?;
    ensure!(k.bytes().all(|b| b.is_ascii_hexdigit()), "看板访问文件异常");
    Ok(k)
}
fn launch(url: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let buf: Vec<_> = url.encode_utf16().chain([0]).collect();
        let null = std::ptr::null();
        // SAFETY: URL consists only of our loopback address and a random fragment, NUL terminated.
        let result =
            unsafe { ShellExecuteW(std::ptr::null_mut(), null, buf.as_ptr(), null, null, 1) };
        ensure!(result as isize > 32, "浏览器未打开，请用上方本机地址");
    }
    #[cfg(not(windows))]
    std::process::Command::new(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    })
    .arg(url)
    .spawn()?;
    Ok(())
}
pub fn serve(home: PathBuf, fps: Option<u8>, port: u16, no_open: bool) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
            let address = listener.local_addr()?.to_string();
            let key = key(&home, (fps.is_some() && port != 0).then_some(port))?;
            let (tx, change) = watch::channel(());
            let mut watch =
                notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
                    if let Ok(ev) = e
                        && ev.paths.iter().any(|p| p.ends_with("updated"))
                    {
                        tx.send_replace(());
                    }
                })?;
            watch.watch(&home, notify::RecursiveMode::NonRecursive)?;
            let url = format!("http://{address}/#{key}");
            let app = router(Arc::new(App {
                home,
                address,
                key,
                fps,
                change,
            }));
            println!("{url}");
            if !no_open {
                launch(&url)?;
            }
            axum::serve(listener, app).await?;
            Ok(())
        })
}
