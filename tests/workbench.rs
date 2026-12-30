//! Launch the user-facing binary with a disposable home. All tests are offline.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;

struct Bench {
    child: Child,
    home: Arc<TempDir>,
    addr: String,
    key: String,
}

// Never inherit a repository or a real desktop profile from the build cache.
fn test_home() -> Arc<TempDir> {
    let base = std::env::var_os("HIAI_WEB_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    assert!(base.is_absolute());
    for ancestor in base.ancestors() {
        let meta = fs::symlink_metadata(ancestor).unwrap();
        assert!(!meta.is_symlink(), "unsafe temporary root");
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(
                meta.file_attributes()
                    & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
                0
            );
        }
        for marker in [".git", ".hiai", "team.toml"] {
            assert!(
                fs::symlink_metadata(ancestor.join(marker))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "test user cannot be inside a project"
            );
        }
    }
    Arc::new(tempfile::tempdir_in(base).unwrap())
}

fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.current_dir(home).env_clear();
    for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMP",
        "TEMP",
        "TMPDIR",
        "PATH",
    ] {
        cmd.env(key, home);
    }
    cmd.env("CODEX_HOME", home.join(".codex"))
        .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("absent/codex.exe"));
    cmd
}

impl Bench {
    fn new(local: bool) -> Self {
        let home = test_home();
        let mut cmd = cli(home.path());
        if local {
            let local = home.path().join("本地项目");
            fs::create_dir(&local).unwrap();
            cmd.arg("--project").arg(&local).arg("ui");
        } else {
            cmd.args(["ui", "--all"]);
        }
        Self::start(home, cmd)
    }
    fn start(home: Arc<TempDir>, mut cmd: Command) -> Self {
        let mut child = cmd.arg("--no-open").stdout(Stdio::piped()).spawn().unwrap();
        let mut url = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut url)
            .unwrap();
        let (addr, key) = url
            .trim()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        assert!(addr.starts_with("127.0.0.1:"));
        Self {
            child,
            home,
            addr: addr.to_owned(),
            key: key.to_owned(),
        }
    }
    fn send(&self, route: &str, id: &str, body: Value) -> (u16, Value) {
        self.with_headers(route, id, body, "")
    }
    fn with_headers(&self, route: &str, id: &str, body: Value, extra: &str) -> (u16, Value) {
        let mut socket = TcpStream::connect(&self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let (method, data) = if body.is_null() {
            ("GET", String::new())
        } else {
            ("POST", body.to_string())
        };
        let project = if id.is_empty() {
            String::new()
        } else {
            format!("X-HIAI-Project: {id}\r\n")
        };
        write!(socket,"{method} /api/{route} HTTP/1.1\r\nHost: {}\r\nOrigin: http://{}\r\nAuthorization: Bearer {}\r\n{project}{extra}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            self.addr,self.addr,self.key,data.len()).unwrap();
        let mut output = String::new();
        socket
            .read_to_string(&mut output)
            .unwrap_or_else(|e| panic!("{method} /api/{route}: {e}"));
        let (headers, raw) = output.split_once("\r\n\r\n").unwrap();
        let status = headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, serde_json::from_str(raw).unwrap_or(json!(raw)))
    }
    fn ok(&self, route: &str, id: &str, body: Value) -> Value {
        let (status, response) = self.send(route, id, body);
        assert_eq!(status, 200, "{response}");
        response
    }
    fn create(&self, name: &str, template: &str) -> String {
        self.ok(
            "project",
            "",
            json!({"op":"create","parent":self.home.path(),"name":name,"template":template}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }
}

fn probe(addr: &str, key: &str, method: &str, path: &str, extra: &str) -> (u16, Value) {
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(socket, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {key}\r\n{extra}Connection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    let (headers, body) = output.split_once("\r\n\r\n").unwrap();
    let code = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(json!(body)))
}

fn board_link(lab: &Bench) -> (String, String) {
    let link = lab.ok("board-link", "", Value::Null);
    let (addr, key) = link["url"]
        .as_str()
        .unwrap()
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .split_once("/#")
        .unwrap();
    assert!(addr.parse::<u16>().is_ok() && key.len() >= 32);
    (format!("127.0.0.1:{addr}"), key.to_owned())
}

#[test]
fn board_authority_and_navigation_are_separate_from_management() {
    let lab = Bench::new(false);
    let (addr, key) = board_link(&lab);
    assert_ne!(addr, lab.addr);
    assert!(key != lab.key && board_link(&lab) == (addr.clone(), key.clone()));
    for url in [
        "/api/board-link",
        "/api/projects",
        "/api/stats",
        "/api/events",
    ] {
        assert_eq!(probe(&lab.addr, &key, "GET", url, "").0, 403);
    }
    for url in ["/api/board", "/api/board/traffic", "/api/events"] {
        assert_eq!(probe(&addr, &lab.key, "GET", url, "").0, 403);
        assert_eq!(
            probe(&addr, &key, "GET", url, "Sec-Fetch-Site: same-site\r\n").0,
            403
        );
        assert_eq!(
            probe(&addr, &key, "GET", url, "Origin: https://example.org\r\n").0,
            403
        );
    }
    for url in [
        "/api/board-link",
        "/api/projects",
        "/api/details",
        "/api/state",
        "/api/stats",
        "/api/traffic",
        "/api/stop",
        "/api/project",
        "/api/action",
        "/app.js",
        "/comms.js",
        "/comms.css",
        "/projects.js",
    ] {
        assert_eq!(probe(&addr, &key, "GET", url, "").0, 404);
        assert_ne!(
            probe(
                &addr,
                &key,
                "POST",
                url,
                &format!("Origin: http://{addr}\r\n")
            )
            .0,
            200
        );
    }
    let nav =
        "Sec-Fetch-Site: same-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n";
    assert_eq!(probe(&addr, "", "GET", "/", nav).0, 200);
    assert_eq!(probe(&addr, "", "GET", "/board.js", nav).0, 403);
    assert_eq!(probe(&addr, &key, "GET", "/api/board", nav).0, 403);
    assert_eq!(
        probe(&addr, "", "GET", "/", "Sec-Fetch-Site: same-site\r\n").0,
        403
    );
    assert_eq!(
        probe(
            &addr,
            "",
            "GET",
            "/",
            &format!("{nav}Origin: https://example.org\r\n")
        )
        .0,
        403
    );
    assert_eq!(probe(&addr, "", "HEAD", "/", nav).0, 403);
    for url in [
        "/",
        "/board.js",
        "/board.css",
        "/particles.js",
        "/relations.js",
    ] {
        let (code, body) = probe(&addr, "", "GET", url, "Sec-Fetch-Site: same-origin\r\n");
        assert_eq!(code, 200);
        assert!(!body.to_string().contains(&lab.key) && !body.to_string().contains(&key));
    }
    assert!(!lab.path(".hiai-user").exists());
}

#[test]
fn desktop_meter_is_grant_scoped_and_only_invalidates_management_usage() {
    let lab = Bench::new(false);
    let id = lab.create("计量演练", "development");
    let (addr, key) = board_link(&lab);
    let header = format!("X-HIAI-Project: {id}\r\n");
    assert_ne!(probe(&addr, &key, "GET", "/api/usage", &header).0, 200);
    assert_eq!(
        probe(&lab.addr, "invalid", "GET", "/api/usage", &header).0,
        403
    );
    assert_eq!(lab.send("usage", "", Value::Null).0, 400);
    for hours in ["0", "100000", "bad"] {
        let h = format!("X-HIAI-Hours: {hours}\r\n");
        assert_eq!(lab.with_headers("usage", &id, Value::Null, &h).0, 400);
    }
    let (status, usage) = lab.with_headers("usage", &id, Value::Null, "X-HIAI-Hours: 24\r\n");
    assert_eq!(status, 200);
    assert_eq!(usage["project_id"], id);
    assert_eq!(usage["hours"], 24);
    assert_eq!(usage["roles"], json!([]));
    assert!(usage["totals"]["calls"].is_null());
    let mut meter = event_stream(&lab);
    let mut viewer = events_at(&addr, &key);
    fs::write(lab.path("计量演练/.hiai/usage.pulse"), b"fixture").unwrap();
    assert_eq!(meter(), "usage");
    fs::write(lab.path("计量演练/.hiai/team.pulse"), b"event").unwrap();
    assert_eq!(viewer(), "update");
    lab.ok("project", "", json!({"op":"detach","id":id}));
    assert_eq!(lab.send("usage", &id, Value::Null).0, 400);
}

#[test]
fn health_changes_invalidate_only_the_management_stream() {
    let lab = Bench::new(false);
    lab.create("operations", "development");
    lab.ok("projects", "", Value::Null);
    let (addr, key) = board_link(&lab);
    let mut panel = event_stream(&lab);
    let mut viewer = events_at(&addr, &key);
    // A state commit without an alert, project update or configuration signal.
    fs::write(lab.path(".hiai-user/health.json"), b"null").unwrap();
    assert_eq!(panel(), "health");
    fs::write(lab.path("operations/.hiai/team.pulse"), b"event").unwrap();
    assert_eq!(viewer(), "update");
}

#[test]
fn board_only_exposes_anonymous_rosters_and_rechecks_grants() {
    let lab = Bench::new(false);
    let (addr, key) = board_link(&lab);
    let id = lab.create("机密标题", "development");
    lab.create("小组", "writing");
    lab.create("没有团队", "empty");
    fs::write(lab.path("小组/team.toml"), "version = 1\n[team]\nname='private'\n[[members]]\nrole='private'\nharness='codex'\ninstructions='sensitive'\n").unwrap();
    let get = |path: &str, headers: &str| probe(&addr, &key, "GET", path, headers);
    let (_, catalog) = get("/api/board", "");
    let rows = catalog["teams"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["members"], 3);
    assert_eq!(rows[1]["members"], 1);
    let alias = rows[0]["id"].as_str().unwrap();
    assert!(alias != id && alias.len() == 32);
    assert_eq!(rows[0], json!({"id":alias,"members":3}));
    let header = format!("X-HIAI-Project: {alias}\r\n");
    let (code, view) = get("/api/board/traffic", &header);
    assert_eq!(code, 200);
    assert_eq!(view["project_id"], alias);
    assert_eq!(
        view["members"],
        json!([
            {"role":"r0","lead":true},{"role":"r1","lead":false},{"role":"r2","lead":false}
        ])
    );
    assert_eq!(view["messages"], json!([]));
    assert_eq!(view["reset"], true);
    assert_eq!(view.as_object().unwrap().len(), 8);
    assert!(view["gravity"]["at"].is_u64());
    assert_eq!(view["gravity"]["pairs"], json!([]));
    let generation = view["generation"].as_str().unwrap();
    assert_ne!(
        generation,
        lab.ok("traffic", &id, Value::Null)["generation"]
    );
    let next = format!("{header}X-HIAI-Generation: {generation}\r\nX-HIAI-After: 0\r\n");
    let delta = get("/api/board/traffic", &next).1;
    assert_eq!(delta["reset"], false);
    assert!(delta.get("gravity").is_none());
    let (_, bad) = get("/api/board/traffic", &format!("X-HIAI-Project: {id}\r\n"));
    assert_eq!(bad, json!({"error":"unavailable"}));
    let mut signal = events_at(&addr, &key);
    fs::write(lab.path("小组/.hiai/traffic.pulse"), b"").unwrap();
    assert_eq!(signal(), "update");
    assert_eq!(get("/api/board", "").1, catalog);
    lab.ok("project", "", json!({"op":"detach","id":id}));
    assert_eq!(
        get("/api/board/traffic", &next),
        (400, json!({"error":"unavailable"}))
    );
    assert_eq!(get("/api/board", "").1["teams"], json!([rows[1]]));
}

#[test]
fn board_standalone_fixed_port_restarts_without_administration() {
    let lab = Bench::new(false);
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let start = || {
        let mut cmd = cli(lab.home.path());
        cmd.args(["board", "--port", &port.to_string()]);
        Bench::start(lab.home.clone(), cmd)
    };
    let app = start();
    assert_eq!(app.addr, format!("127.0.0.1:{port}"));
    assert_eq!(app.ok("board", "", Value::Null), json!({"teams":[]}));
    assert_eq!(app.send("board-link", "", Value::Null).0, 404);
    assert_ne!(app.send("stop", "", json!({})).0, 200);
    let key = app.key.clone();
    {
        let mut signal = event_stream(&app);
        lab.create("私密项目", "development");
        assert_eq!(signal(), "update");
    }
    assert_eq!(app.ok("board", "", Value::Null)["teams"][0]["members"], 3);
    // Simulate a second process reading the grant between publishing its
    // JSON record and committing the project's marker. Such a project must
    // not yet be listed or watched. The commit pulse alone must wake us.
    let grants = lab.path(".hiai-user/projects");
    let pulse = grants.join("grants.pulse");
    assert_eq!(fs::metadata(&pulse).unwrap().len(), 0);
    let marker = lab.path("私密项目/.hiai/global-id");
    let pending = marker.with_file_name("pending-marker");
    fs::rename(&marker, &pending).unwrap();
    assert_eq!(app.ok("board", "", Value::Null), json!({"teams":[]}));
    fs::rename(&pending, &marker).unwrap();
    {
        let mut signal = event_stream(&app);
        tempfile::NamedTempFile::new_in(&grants)
            .unwrap()
            .persist(&pulse)
            .unwrap();
        assert_eq!(signal(), "update");
    }
    assert_eq!(app.ok("board", "", Value::Null)["teams"][0]["members"], 3);
    drop(app);
    let resumed = start();
    assert!(resumed.key == key && key != lab.key);
    assert_eq!(resumed.send("state", "", Value::Null).0, 404);
    assert_eq!(
        resumed.ok("board", "", Value::Null)["teams"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn board_events_close_with_workbench() {
    let lab = Bench::new(false);
    let (addr, key) = board_link(&lab);
    let mut socket = TcpStream::connect(&addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(socket, "GET /api/events HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {key}\r\nConnection: close\r\n\r\n").unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line.trim() == "data: ready" {
            break;
        }
    }
    assert_eq!(lab.ok("stop", "", json!({})), json!({"closed":true}));
    let mut tail = String::new();
    reader.read_to_string(&mut tail).unwrap();
    assert!(!tail.contains("data:"));
}

#[test]
fn traffic_snapshot_respects_grants_and_never_exposes_private_fields() {
    let lab = Bench::new(false);
    let id = lab.create("拓扑测试", "development");
    let snapshot = lab.ok("traffic", &id, Value::Null);
    assert_eq!(snapshot["project_id"], id);
    assert_eq!(snapshot["state"], "draft");
    assert_eq!(snapshot["members"].as_array().unwrap().len(), 3);
    assert_eq!(snapshot["messages"], json!([]));
    assert_eq!(snapshot["reset"], true);
    for field in [
        "path",
        "address",
        "instructions",
        "body",
        "binding_token",
        "revision",
        "team.toml",
    ] {
        assert!(!snapshot.to_string().contains(field), "{field}");
    }
    let delta_headers = format!(
        "X-HIAI-After: 0\r\nX-HIAI-Generation: {}\r\n",
        snapshot["generation"].as_str().unwrap()
    );
    let (code, delta) = lab.with_headers("traffic", &id, Value::Null, &delta_headers);
    assert_eq!(code, 200);
    assert_eq!(delta["reset"], false);
    for raw in ["-1", "9007199254740992", "secret"] {
        assert_eq!(
            lab.with_headers(
                "traffic",
                &id,
                Value::Null,
                &format!("X-HIAI-After: {raw}\r\n")
            )
            .0,
            400
        );
    }
    fs::write(
        lab.path("拓扑测试/team.toml"),
        "invalid = 'do not expose me'",
    )
    .unwrap();
    let bad = lab.ok("traffic", &id, Value::Null);
    assert_eq!(bad["state"], "invalid");
    assert_eq!(bad["members"], json!([]));
    assert!(!bad.to_string().contains("do not expose me"));
    lab.ok("project", "", json!({"op":"detach","id":id}));
    for target in [&id[..], "", "../invalid", "launch"] {
        let (code, v) = lab.send("traffic", target, Value::Null);
        assert_eq!(code, 400);
        assert_eq!(v["state"], "unavailable");
        assert_eq!(v["messages"], json!([]));
        assert_eq!(v["members"], json!([]));
        assert!(!v.to_string().contains("拓扑测试"));
    }
}

fn event_stream(lab: &Bench) -> impl FnMut() -> String {
    events_at(&lab.addr, &lab.key)
}

fn events_at(addr: &str, key: &str) -> impl FnMut() -> String {
    events_with_timeout(addr, key, Duration::from_secs(5))
}

fn events_with_timeout(addr: &str, key: &str, timeout: Duration) -> impl FnMut() -> String {
    let mut socket = TcpStream::connect(addr).unwrap();
    socket.set_read_timeout(Some(timeout)).unwrap();
    write!(socket,"GET /api/events HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {key}\r\n\r\n").unwrap();
    let mut reader = BufReader::new(socket);
    let mut next_event = move || {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if let Some(s) = line.trim().strip_prefix("data: ") {
                return s.to_owned();
            }
        }
    };
    assert_eq!(next_event(), "ready");
    next_event
}

#[test]
fn traffic_events_include_an_unselected_project_before_first_catalog_fetch() {
    let lab = Bench::new(false);
    let first = lab.create("已打开", "development");
    lab.create("尚未打开", "writing");
    lab.ok("traffic", &first, Value::Null);
    let mut next_event = event_stream(&lab);
    fs::write(lab.path("尚未打开/.hiai/team.pulse"), b"offline-fixture").unwrap();
    assert_eq!(next_event(), "update");
}

#[cfg(windows)]
#[test]
fn writer_changes_refresh_the_bound_role_without_replaying_traffic() {
    let lab = Bench::new(false);
    let id = lab.create("休眠测试", "development");
    let root = lab.path("休眠测试");
    let home = lab.path(".codex");
    let directory = home.join("thread-writer-locks");
    fs::create_dir_all(&directory).unwrap();
    fs::create_dir_all(home.join("sessions")).unwrap();
    let thread = uuid::Uuid::new_v4().to_string();
    let turn = uuid::Uuid::new_v4().to_string();
    let role = format!("codex:{thread}");
    let rollout = home
        .join("sessions")
        .join(format!("rollout-2026-01-01T12-00-00-{thread}.jsonl"));
    fs::write(&rollout, b"fixture").unwrap();
    let state = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    state.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,cwd TEXT,archived INTEGER,archived_at INTEGER,
        rollout_path TEXT,attached_thread_parent_id TEXT,agent_path TEXT,source TEXT,thread_source TEXT,history_mode TEXT);
        CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);").unwrap();
    state
        .execute(
            "INSERT INTO threads VALUES(?,?,0,NULL,?,NULL,NULL,'vscode','user','paginated')",
            rusqlite::params![thread, root.to_str(), rollout.to_str()],
        )
        .unwrap();
    let run = |args: &[&str], event: Option<&str>| {
        let mut command = cli(lab.home.path());
        command
            .arg("--project")
            .arg(&root)
            .args(args)
            .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("absent/codex.exe"));
        let mut p = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(name) = event {
            let payload =
                json!({"session_id":thread,"cwd":root,"turn_id":turn,"hook_event_name":name});
            p.stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
        }
        let out = p.wait_with_output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    };
    fs::write(root.join("team.toml"),"version=1\n[team]\nname='Test'\n[[members]]\nrole='writer'\nharness='codex'\nmode='existing'\ninstructions='offline fixture'\n").unwrap();
    run(&["install"], None);
    run(&["hook", "codex"], Some("UserPromptSubmit"));
    run(&["team", "bind", "@writer", &role], None);
    run(&["team", "up"], None);
    run(&["hook", "codex"], Some("SessionEnd"));
    let catalog = lab.ok("projects", "", Value::Null);
    assert_eq!(catalog["projects"][0]["sleeping"], 1);
    assert_eq!(catalog["projects"][0]["offline"], 0);
    run(
        &["send", "@writer", "offline local test", "--no-push"],
        None,
    );
    let first = lab.ok("traffic", &id, Value::Null);
    assert_eq!(first["members"][0]["phase"], "sleeping");
    assert_eq!(first["messages"].as_array().unwrap().len(), 1);
    let h = format!(
        "X-HIAI-After: {}\r\nX-HIAI-Generation: {}\r\n",
        first["cursor"],
        first["generation"].as_str().unwrap()
    );
    let lock = directory.join(format!("{thread}.lock"));
    let mut live = event_stream(&lab);
    let simulated_writer = fs::File::create(&lock).unwrap();
    simulated_writer.lock().unwrap();
    assert_eq!(live(), "update");
    let (status, loaded) = lab.with_headers("traffic", &id, Value::Null, &h);
    assert_eq!(status, 200);
    assert_eq!(loaded["members"][0]["phase"], "ready");
    assert_eq!(loaded["members"][0]["lifecycle"], "present");
    assert_eq!(loaded["reset"], false);
    assert_eq!(loaded["messages"], json!([]));
    let mut closed = event_stream(&lab);
    drop(simulated_writer);
    fs::remove_file(lock).unwrap();
    assert_eq!(closed(), "update");
    let final_state = lab.ok("state", &id, Value::Null);
    assert_eq!(final_state["team"]["members"][0]["phase"], "sleeping");
    assert_eq!(final_state["team"]["members"][0]["address"], role);
    let quiet = lab.ok(
        "action",
        &id,
        json!({"action":"send","role":"writer",
        "body":"passive result","kind":"result","key":uuid::Uuid::new_v4().to_string(),
        "revision":final_state["team"]["revision"]}),
    );
    assert_eq!(quiet["route"], "silent");
    let counts = lab.ok("stats", &id, Value::Null);
    assert_eq!(counts["totals"]["silent"], 1);
    assert_eq!(counts["totals"]["requests"], 0);
    assert_eq!(counts["totals"]["wakes"], 0);
    assert_eq!(
        lab.ok("state", &id, Value::Null)["team"]["members"][0]["phase"],
        "sleeping"
    );
}

#[test]
fn traffic_cli_native_peer_edges_wake_other_tabs_before_receipt_and_reply() {
    // Synthetic, local-only members. No team up, account, launcher, or model.
    let lab = Bench::new(false);
    let a = lab.create("前台标签", "development");
    let b = lab.create("另一团队", "development");
    let root = lab.path("另一团队");
    let source_id = uuid::Uuid::new_v4().to_string();
    let target_id = uuid::Uuid::new_v4().to_string();
    let call = |peer: &str, args: &[&str]| {
        let out = cli(lab.home.path())
            .env("CODEX_THREAD_ID", peer)
            .arg("--project")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let toml = "version = 1\n[team]\nname='T'\n[[members]]\nrole='a'\nharness='codex'\ninstructions='first'\n[[members]]\nrole='b'\nharness='codex'\ninstructions='second'\n";
    fs::write(root.join("team.toml"), toml).unwrap();
    call(&source_id, &["whoami"]);
    call(&target_id, &["whoami"]);
    call(&source_id, &["team", "bind", "@a"]);
    call(&target_id, &["team", "bind", "@b"]);
    let sql = rusqlite::Connection::open(root.join(".hiai/mail.sqlite3")).unwrap();
    let spec = r#"{"name":"T","members":[{"role":"a","title":"a","harness":"codex","instructions":"first"},{"role":"b","title":"b","harness":"codex","instructions":"second"}]}"#;
    sql.execute(
        "UPDATE hiai_team_runtime SET revision='private',spec=?1 WHERE singleton=1",
        [spec],
    )
    .unwrap();
    lab.ok("traffic", &a, Value::Null);
    let first = lab.ok("traffic", &b, Value::Null);
    assert_eq!(first["state"], "ready");
    let delta = |v: &Value| {
        let h = format!(
            "X-HIAI-After: {}\r\nX-HIAI-Generation: {}\r\n",
            v["cursor"],
            v["generation"].as_str().unwrap()
        );
        let (code, next) = lab.with_headers("traffic", &b, Value::Null, &h);
        assert_eq!(code, 200);
        assert_eq!(next["reset"], false);
        next
    };
    let mut event = event_stream(&lab);
    let sent = call(&source_id, &["send", "@b", "fixture-out", "--no-push"]);
    assert_eq!(event(), "update");
    let req = delta(&first);
    assert_eq!(req["messages"].as_array().unwrap().len(), 1);
    assert_eq!(req["messages"][0]["from"], "a");
    assert_eq!(req["messages"][0]["to"], "b");
    assert_eq!(req["messages"][0]["reply"], false);
    assert!(!req.to_string().contains("fixture-out"));
    assert!(call(&source_id, &["status", sent["id"].as_str().unwrap()])["read_ms"].is_null());
    drop(event);
    let mut event = event_stream(&lab);
    call(
        &target_id,
        &[
            "reply",
            sent["id"].as_str().unwrap(),
            "fixture-back",
            "--no-push",
        ],
    );
    assert_eq!(event(), "update");
    let answer = delta(&req);
    assert_eq!(answer["messages"].as_array().unwrap().len(), 1);
    assert_eq!(answer["messages"][0]["from"], "b");
    assert_eq!(answer["messages"][0]["to"], "a");
    assert_eq!(answer["messages"][0]["reply"], true);
    assert!(!answer.to_string().contains("fixture-back"));
    assert_eq!(delta(&answer)["messages"], json!([]));
    assert_eq!(lab.ok("traffic", &a, Value::Null)["messages"], json!([]));
}
impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn hub_is_read_only_until_registration_and_isolates_tabs_and_summaries() {
    let lab = Bench::new(false);
    let list = lab.ok("projects", "", Value::Null);
    assert_eq!(list["projects"], json!([]));
    assert!(!lab.path(".hiai").exists() && !lab.path(".hiai-user").exists());
    let a = lab.create("中文 稿件", "writing");
    let b = lab.create("开发组", "development");
    assert_ne!(a, b);
    let one = lab.ok("state", &a, Value::Null);
    let two = lab.ok("state", &b, Value::Null);
    assert_eq!(one["team"]["members"][0]["role"], "editor");
    assert_eq!(two["team"]["members"][0]["role"], "lead");
    assert_eq!(one["team"]["state"], "draft");
    let saved = one["config"]
        .as_str()
        .unwrap()
        .replace("中文 稿件", "改名后的团队");
    let payload = json!({"action":"save","text":saved,"before":one["config"]});
    assert_eq!(lab.send("action", "", payload.clone()).0, 400);
    assert_eq!(lab.send("action", &b, payload.clone()).0, 400);
    lab.ok("action", &a, payload.clone());
    assert_eq!(lab.send("action", &a, payload).0, 400);
    assert_eq!(lab.ok("state", &b, Value::Null)["config"], two["config"]);
    let list = lab.ok("projects", "", Value::Null);
    assert_eq!(list["projects"].as_array().unwrap().len(), 2);
    assert!(!list.to_string().contains("instructions"));
    assert!(!list.to_string().contains("messages"));
    let result = cli(lab.home.path()).arg("projects").output().unwrap();
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["projects"],
        list["projects"]
    );
    assert_eq!(lab.ok("details", &a, Value::Null)["sessions"], json!([]));
    assert_eq!(lab.send("state", "../not-an-id", Value::Null).0, 400);
}

#[test]
fn attach_revoke_and_reenroll_keep_contents_and_invalidate_old_id() {
    let lab = Bench::new(false);
    let root = lab.path("已有目录");
    fs::create_dir(&root).unwrap();
    let config = root.join("team.toml");
    fs::write(&config, include_str!("../templates/default-team.toml")).unwrap();
    let attach = json!({"op":"attach","path":root});
    let one = lab.ok("project", "", attach.clone());
    let id = one["id"].as_str().unwrap();
    assert_eq!(one, lab.ok("project", "", attach.clone()));
    let detach = json!({"op":"detach","id":id});
    lab.ok("project", "", detach.clone());
    assert_eq!(lab.send("state", id, Value::Null).0, 400);
    assert_eq!(lab.send("details", id, Value::Null).0, 400);
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        include_str!("../templates/default-team.toml")
    );
    assert!(root.join(".hiai/mail.sqlite3").is_file());
    let two = lab.ok("project", "", attach);
    assert_ne!(one["id"], two["id"]);
    assert_eq!(lab.send("project", "", detach).0, 400);
    assert_eq!(
        lab.send(
            "action",
            id,
            json!({"action":"save","before":null,"text":"bad"})
        )
        .0,
        400
    );
    assert_eq!(
        lab.ok("state", two["id"].as_str().unwrap(), Value::Null)["team"]["state"],
        "draft"
    );
}

#[test]
fn rejects_path_traversal_and_existing_directories_and_lists_stale_grants() {
    let lab = Bench::new(false);
    for name in [
        "..",
        ".",
        "a/b",
        "a\\b",
        "CON.txt",
        "trailing.",
        " ",
        ".hiai",
        ".git",
        "C:",
        "a\nb",
    ] {
        assert_eq!(
            lab.send(
                "project",
                "",
                json!({"op":"create","parent":lab.home.path(),"name":name,"template":"empty"})
            )
            .0,
            400
        );
    }
    let id = lab.create("工作目录", "empty");
    let root = lab.path("工作目录");
    assert_eq!(lab.send("project","",json!({"op":"create","parent":lab.home.path(),"name":"工作目录","template":"development"})).0,400);
    assert!(!root.join("team.toml").exists());
    assert_eq!(
        lab.send("project", "", json!({"op":"attach","path":"."})).0,
        400
    );
    assert_eq!(
        lab.send("project", "", json!({"op":"open_folder","path":root}))
            .0,
        422
    );
    fs::write(
        root.join(".hiai/global-id"),
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    fs::write(lab.path(".hiai-user/projects/bad.json"), "ignored").unwrap();
    let old = lab.ok("projects", "", Value::Null);
    assert_eq!(old["invalid"], 1);
    assert_eq!(old["projects"][0]["state"], "unavailable");
    assert_eq!(lab.send("state", &id, Value::Null).0, 400);
    let current = lab.ok("project", "", json!({"op":"attach","path":root}));
    lab.ok("project", "", json!({"op":"detach","id":id}));
    assert_eq!(
        lab.ok("state", current["id"].as_str().unwrap(), Value::Null)["team"]["state"],
        "empty"
    );
}

#[test]
fn local_launch_is_not_an_implicit_global_grant_or_a_revocation_bypass() {
    let lab = Bench::new(true);
    let list = lab.ok("projects", "", Value::Null);
    assert_eq!(list["projects"][0]["registered"], false);
    assert!(!lab.path(".hiai-user").exists());
    let key = list["initial"].as_str().unwrap();
    assert_eq!(lab.ok("state", key, Value::Null)["project"], "本地项目");
    let registered = lab.ok(
        "project",
        "",
        json!({"op":"attach","path":lab.path("本地项目")}),
    );
    assert_eq!(lab.send("state", key, Value::Null).0, 400);
    lab.ok("project", "", json!({"op":"detach","id":registered["id"]}));
    assert_eq!(lab.send("state", key, Value::Null).0, 400);
    assert_eq!(lab.ok("projects", "", Value::Null)["projects"], json!([]));
}

#[test]
fn native_bindings_route_through_original_hooks_and_do_not_import_history() {
    let lab = Bench::new(false);
    let id = lab.create("原会话混合组", "development");
    let root = lab.path("原会话混合组");
    let first = uuid::Uuid::new_v4().to_string();
    let lead = format!("codex:{first}");
    let hook = |host: &str, key: &str, event: &str, cli_hint: bool| {
        let mut child = cli(lab.home.path())
            .arg("--project")
            .arg(&root)
            .args(["hook", host])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({"session_id":key,"hook_event_name":event,"transcript_path":if cli_hint{"x/antigravity-cli/demo"}else{"x/antigravity/demo"}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let run = |args: &[&str], as_lead: bool| {
        let mut cmd = cli(lab.home.path());
        cmd.arg("--project").arg(&root);
        if as_lead {
            cmd.env("CODEX_THREAD_ID", &first);
        }
        let out = cmd.args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let config = lab.ok("state", &id, Value::Null)["config"].clone();
    hook("codex", &first, "SessionStart", false);
    let bind = |role: &str, address: &str| json!({"action":"bind","role":role,"address":address,"config":config,"revision":null,"token":null});
    lab.ok("action", &id, bind("lead", &lead));
    assert_eq!(lab.send("action", &id, bind("dev", &lead)).0, 400);
    let dev = uuid::Uuid::new_v4().to_string();
    hook("codex", &dev, "SessionStart", false);
    lab.ok("action", &id, bind("dev", &format!("codex:{dev}")));
    let review = uuid::Uuid::new_v4().to_string();
    hook("agy", &review, "PreInvocation", true);
    lab.ok("action", &id, bind("review", &format!("agy-cli:{review}")));
    let up = lab.ok("action", &id, json!({"action":"up","config":config}));
    assert_eq!(up["handshakes"], 0);
    assert_eq!(up["team"]["native_count"], 3);
    assert_eq!(run(&["whoami"], true)["role"], "lead");
    let request = run(
        &["send", "@项目负责人", "原会话专用编号", "--no-push"],
        false,
    );
    let mid = request["id"].as_str().unwrap();
    let notice = hook("codex", &first, "UserPromptSubmit", false);
    assert!(notice.contains(mid) && notice.contains("@lead"));
    let opened = run(&["read", mid], true);
    assert_eq!(opened["recipient_role"]["role"], "lead");
    assert_eq!(opened["body"], "原会话专用编号");
    run(&["reply", mid, "原会话回执"], true);
    let answer = lab.ok("state", &id, Value::Null);
    assert_eq!(answer["messages"][1]["body"], "原会话回执");
    assert_eq!(answer["messages"][1]["from"], "lead");
    let old_token = answer["team"]["members"][0]["binding_token"].clone();
    let unbind = json!({"action":"unbind","role":"lead","config":config,"revision":answer["team"]["revision"],"token":old_token});
    lab.ok("action", &id, unbind.clone());
    assert_eq!(lab.send("action", &id, unbind).0, 400);
    assert_eq!(run(&["whoami"], true)["role"], Value::Null);
    run(&["team", "bind", "@lead"], true);
    assert_eq!(lab.ok("state", &id, Value::Null)["team"]["state"], "ready");
    assert_eq!(lab.ok("state", &id, Value::Null)["messages"], json!([]));
    assert_eq!(
        run(&["status", mid], false)["reply_id"],
        answer["messages"][1]["id"]
    );
}

#[test]
fn wizard_preserves_per_role_modes_and_rejects_incomplete_mixes_before_launch() {
    let lab = Bench::new(false);
    let create = |name: &str, modes: Value| {
        lab.send("project","",json!({
        "op":"create","name":name,"parent":lab.home.path(),"template":"development","modes":modes
    }))
    };
    assert_eq!(create("不兼容", json!({"nonexistent":"existing"})).0, 400);
    assert!(!lab.path("不兼容").exists());
    assert_eq!(create("错误值", json!({"lead":"unknown"})).0, 422);
    let (code, created) = create(
        "混合团队",
        json!({"lead":"desktop","dev":"existing","review":"managed"}),
    );
    assert_eq!(code, 200, "{created}");
    let id = created["id"].as_str().unwrap();
    let initial = lab.ok("state", id, Value::Null);
    let members = &initial["team"]["members"];
    assert_eq!(members[0]["phase"], "pending_desktop");
    assert_eq!(members[1]["phase"], "needs_binding");
    assert_eq!(members[2]["provision"], "managed");
    let raw = initial["config"].as_str().unwrap();
    assert!(raw.contains("desktop") && raw.contains("existing"));
    let choices = lab.ok(
        "action",
        id,
        json!({"action":"validate","text":raw.replace("desktop","managed")}),
    );
    assert_eq!(choices["spec"]["members"][0]["provision"], "managed");
    // No provider is allowed to run while an existing-session slot is unresolved.
    let denied = lab.send("action", id, json!({"action":"up","config":raw}));
    assert_eq!(denied.0, 400);
    assert!(denied.1["error"].as_str().unwrap().contains("绑定"));
    let still = lab.ok("state", id, Value::Null);
    assert!(still["team"]["members"][0]["desktop_pending"].is_null());
    assert!(still["team"]["members"][2]["address"].is_null());
    let peer = uuid::Uuid::new_v4();
    let address = format!("codex:{peer}");
    let output = cli(lab.home.path())
        .arg("--project")
        .arg(lab.path("混合团队"))
        .env("CODEX_THREAD_ID", peer.to_string())
        .arg("whoami")
        .output()
        .unwrap();
    assert!(output.status.success());
    lab.ok("action",id,json!({"action":"save","text":raw,"before":raw,"selections":[{"role":"dev","address":address}]}));
    let bound = lab.ok("state", id, Value::Null);
    let dev = &bound["team"]["members"][1];
    assert_eq!(dev["mode"], "native");
    assert_eq!(dev["address"], address);
    assert_eq!(dev["provision"], "existing");
    assert!(
        !bound["config"]
            .as_str()
            .unwrap()
            .contains(&peer.to_string())
    );
    let changed = raw.replace("existing", "managed");
    let selection = json!({"role":"dev","address":null,"token":dev["binding_token"]});
    lab.ok(
        "action",
        id,
        json!({"action":"save","text":changed,"before":raw,"selections":[selection]}),
    );
    let cleared = lab.ok("state", id, Value::Null);
    assert_eq!(cleared["team"]["members"][1]["mode"], "managed");
    assert!(cleared["team"]["members"][1]["address"].is_null());
}

#[test]
fn classified_notes_refresh_the_workbench_without_notifying_a_host_or_disclosing_bodies() {
    let bench = Bench::new(false);
    let project = bench.create("收信统计", "development");
    let empty = bench.create("隔离统计", "writing");
    let root = bench.path("收信统计");
    let code = "version=1\n[team]\nname='notes'\n[[members]]\nrole='editor'\ntitle='Editor'\nharness='codex'\nmode='existing'\ninstructions='PRIVATE-DUTY'\n";
    fs::write(root.join("team.toml"), code).unwrap();
    let peer = uuid::Uuid::new_v4().to_string();
    let run = |args: &[&str]| {
        let out = cli(bench.home.path())
            .arg("--project")
            .arg(&root)
            .env("CODEX_THREAD_ID", &peer)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    run(&["whoami"]);
    run(&["team", "bind", "@editor"]);
    let team = run(&["team", "up"]);
    assert_eq!(team["handshakes"], 0);
    let before = bench.ok("stats", &project, Value::Null);
    assert!(before["since_ms"].is_null());
    assert!(bench.send("stats", "", Value::Null).0 != 200);
    let token = uuid::Uuid::new_v4().to_string();
    let mut op = json!({"action":"send","role":"editor","key":token,"revision":team["team"]["revision"],
        "body":"PRIVATE-TEST-BODY","kind":"progress"});
    let _ = bench.ok("projects", "", Value::Null);
    let mut stream = event_stream(&bench);
    let receipt = bench.ok("action", &project, op.clone());
    assert_eq!(receipt["route"], "silent");
    assert_eq!(receipt["kind"], "progress");
    assert_eq!(receipt["silent"], true);
    assert_eq!(stream(), "update");
    let duplicate = bench.ok("action", &project, op.clone());
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["id"], receipt["id"]);
    op["kind"] = json!("ack");
    assert_eq!(bench.send("action", &project, op.clone()).0, 400);
    op["notify"] = json!(true);
    assert_eq!(bench.send("action", &project, op).0, 400);
    let state = bench.ok("state", &project, Value::Null);
    assert_eq!(state["messages"][0]["kind"], "progress");
    assert_eq!(state["messages"][0]["silent"], true);
    assert_eq!(state["messages"][0]["body"], "PRIVATE-TEST-BODY");
    assert!(state["messages"][0]["read_at"].is_null());
    let traffic = bench.ok("traffic", &project, Value::Null);
    assert_eq!(traffic["messages"][0]["route"], "silent");
    assert_eq!(traffic["messages"].as_array().unwrap().len(), 1);
    let report = bench.ok("stats", &project, Value::Null);
    assert_eq!(report["totals"]["requests"], 0);
    assert_eq!(report["totals"]["silent"], 1);
    assert_eq!(report["totals"]["wakes"], 0);
    assert_eq!(report["by_kind"]["progress"], 1);
    assert_eq!(report["roles"][0]["messages"], 1);
    assert_eq!(report["roles"][0]["role"], "editor");
    assert_eq!(
        bench.ok("stats", &empty, Value::Null)["totals"]["messages"],
        0
    );
    for view in [traffic, report] {
        let output = view.to_string();
        for private in [
            "PRIVATE-DUTY",
            "PRIVATE-TEST-BODY",
            &peer,
            &token,
            receipt["id"].as_str().unwrap(),
        ] {
            assert!(!output.contains(private), "private field in projection");
        }
    }
    assert!(run(&["inbox"])["messages"].as_array().unwrap().is_empty());
    let inbox = run(&["inbox", "--silent"]);
    assert_eq!(inbox["messages"][0]["id"], receipt["id"]);
    assert!(inbox["messages"][0]["reply_command"].is_null());
    assert!(bench.ok("state", &project, Value::Null)["messages"][0]["read_at"].is_number());
}

// An authenticated console runs outside the failing sender process. Two
// managers compete for a single notice. No real desktop, user profile,
// browser, model, shell callback or second message is involved.
#[test]
fn native_failure_recovers_without_new_mail_and_updates_the_existing_edge() {
    let home = test_home();
    let stub = home.path().join("codex.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/notify.rs");
    let mut compiler = Command::new("rustc");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        compiler.creation_flags(0x08000000);
    }
    let built = compiler
        .current_dir(home.path())
        .arg("--edition=2024")
        .arg(source)
        .arg("-o")
        .arg(&stub)
        .status()
        .unwrap();
    assert!(built.success());
    let start = || {
        let mut c = cli(home.path());
        c.args(["ui", "--all"])
            .env("CODEX_APP_RUNTIME_CLI_PATH", &stub);
        Bench::start(home.clone(), c)
    };
    let lab = start();
    let id = lab.create("runtime-test", "development");
    let root = lab.path("runtime-test");
    let peer = uuid::Uuid::new_v4().to_string();
    let sql = rusqlite::Connection::open(root.join(".hiai/mail.sqlite3")).unwrap();
    let call = |as_peer: bool, args: &[&str]| {
        let mut c = cli(home.path());
        if as_peer {
            c.env("CODEX_THREAD_ID", &peer);
        }
        let out = c
            .env(
                "CODEX_APP_RUNTIME_CLI_PATH",
                home.path().join("absent/codex.exe"),
            )
            .arg("--project")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    fs::write(root.join("team.toml"),
        "version=1\n[team]\nname='runtime'\n[[members]]\nrole='audit'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n").unwrap();
    call(true, &["whoami"]);
    call(true, &["team", "bind", "@audit"]);
    assert_eq!(call(false, &["team", "up"])["state"], "ready");
    // Active legacy desktop with no turn listener uses the native path.
    sql.execute(
        "UPDATE peers SET lifecycle='active' WHERE address=?",
        [format!("codex:{peer}")],
    )
    .unwrap();
    let other = start();
    let mut event = event_stream(&lab);
    let request = [
        "send",
        "@audit",
        "private-test-body",
        "--key",
        "notice-test",
    ];
    let queued = call(false, &request);
    assert_eq!(queued["route"], "retry_pending", "{queued}");
    let message = queued["id"].as_str().unwrap();
    let snapshot = lab.ok("traffic", &id, Value::Null);
    assert_eq!(snapshot["messages"][0]["route"], "retry_pending");
    let cursor = format!(
        "X-HIAI-After: {}\r\nX-HIAI-Generation: {}\r\n",
        snapshot["cursor"],
        snapshot["generation"].as_str().unwrap()
    );
    let current = || {
        let (status, delta) = lab.with_headers("traffic", &id, Value::Null, &cursor);
        assert_eq!(status, 200);
        assert_eq!(delta["reset"], false);
        assert_eq!(delta["messages"], json!([]));
        assert_eq!(delta["cursor"], snapshot["cursor"]);
        assert_eq!(delta["updates"][0]["seq"], snapshot["cursor"]);
        assert!(!delta.to_string().contains("private-test-body"));
        delta["updates"][0]["route"].as_str().unwrap().to_owned()
    };
    let until = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        assert_eq!(event(), "update");
        // A rejected queue cue can end in delivery_unknown. There is no next
        // recovery event then, so surface the terminal route before reading SSE again.
        match current().as_str() {
            "codex_queued" => break,
            "retry_pending" | "pushing" => {}
            route => panic!("unexpected native recovery route from SSE update: {route}"),
        }
        assert!(std::time::Instant::now() < until);
    }
    // No reread of the inbox and no second message caused the change.
    let log = home.path().join("notice-count.txt");
    let expected = format!("{peer} {message}\n");
    assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    let saved = call(false, &["status", message]);
    assert_eq!(saved["route"], "codex_queued");
    assert!(saved["read_ms"].is_null());
    let same = call(false, &request);
    assert_eq!(same["duplicate"], true);
    assert_eq!(same["id"], message);
    assert_eq!(call(true, &["read", message])["acknowledged"], true);
    assert_eq!(event(), "update");
    assert_eq!(current(), "read");
    assert_eq!(
        sql.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        sql.query_row("SELECT COUNT(*) FROM hiai_push_recovery", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    drop(event);
    drop(other);
    drop(lab);

    // No management listener is present for the next enqueue. A restart
    // must discover the durable ticket even though it missed both pulses.
    let orphan = call(
        false,
        &[
            "send",
            "@audit",
            "private-test-body",
            "--key",
            "restart-test",
        ],
    );
    assert_eq!(orphan["route"], "retry_pending");
    let pending_id = orphan["id"].as_str().unwrap();
    let retired = call(
        false,
        &[
            "send",
            "@audit",
            "private-test-body",
            "--key",
            "already-read",
        ],
    );
    let signed = retired["id"].as_str().unwrap();
    assert_eq!(call(true, &["read", signed])["acknowledged"], true);
    // Optional wall-clock test crosses the full 63.5 s local lock backoff.
    // This switch exists only in the disposable test, never in HIAI.
    let long = std::env::var_os("HIAI_QA_LONG_LOCK").is_some();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(".hiai/team.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let started = std::time::Instant::now();
    let reopened = start();
    let mut received = events_with_timeout(&reopened.addr, &reopened.key, Duration::from_secs(45));
    std::thread::sleep(if long {
        Duration::from_secs(70)
    } else {
        Duration::from_millis(2300)
    });
    assert_eq!(
        sql.query_row(
            "SELECT attempt FROM hiai_push_recovery WHERE message_id=? AND claimed_at IS NULL",
            [pending_id],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    drop(lock);
    let until = std::time::Instant::now() + Duration::from_secs(45);
    while sql
        .query_row("SELECT COUNT(*) FROM hiai_push_recovery", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
        != 0
    {
        assert_eq!(received(), "update");
        assert!(std::time::Instant::now() < until);
    }
    assert_eq!(
        call(false, &["status", pending_id])["route"],
        "codex_queued"
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!("{expected}{peer} {pending_id}\n")
    );
    eprintln!(
        "recovered after restart and lock release in {:?}, one notification",
        started.elapsed()
    );
}
