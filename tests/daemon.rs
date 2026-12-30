//! Exercise the real supervisor, worker and CLI in disposable, isolated homes.
//! Never change login settings, invoke a provider or target the real desktop.
use notify::Watcher;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Lab {
    _dir: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}
impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = dir.path().join("user");
        let project = dir.path().join("项目 with spaces");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&project).unwrap();
        Self {
            _dir: dir,
            home,
            project,
        }
    }
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear().current_dir(&self.project);
        for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG", "COMSPEC"] {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        for key in [
            "USERPROFILE",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "TMP",
            "TEMP",
            "TMPDIR",
            "PATH",
        ] {
            cmd.env(key, &self.home);
        }
        cmd.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("missing/codex.exe"),
        );
        cmd
    }
    fn call(&self, args: &[&str]) -> Value {
        decode(self.cmd().args(args).output().unwrap())
    }
    fn user(&self, peer: &str, args: &[&str]) -> Value {
        decode(
            self.cmd()
                .env("CODEX_THREAD_ID", peer)
                .args(args)
                .output()
                .unwrap(),
        )
    }
    fn status(&self) -> Value {
        self.call(&["daemon", "status"])
    }
    fn service(&self) -> PathBuf {
        self.home.join(".hiai-user/daemon")
    }
    fn enrolled(&self) -> String {
        self.call(&["install", "--global"]);
        self.call(&["init"]);
        let dest = Uuid::new_v4().to_string();
        fs::write(self.project.join("team.toml"),
            "version=1\n[team]\nname='local'\n[[members]]\nrole='ops'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n").unwrap();
        self.user(&dest, &["whoami"]);
        self.user(&dest, &["team", "bind", "@ops"]);
        assert_eq!(self.call(&["team", "up"])["state"], "ready");
        dest
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        if self.service().exists() {
            let _ = self.cmd().args(["daemon", "stop"]).output();
        }
    }
}

#[test]
fn runtime_filters_short_incidents_and_confirms_a_burst_before_the_hour() {
    use rusqlite::{Connection, params};
    let lab = Lab::new();
    let dest = lab.enrolled();
    let status = lab.call(&["daemon", "start"]);
    assert_eq!(status["state"], "running");
    let db = Connection::open(lab.project.join(".hiai/mail.sqlite3")).unwrap();
    let health = Events::on(&lab.home.join(".hiai-user"), "health.json");
    let state = || -> Value {
        serde_json::from_slice(&fs::read(lab.home.join(".hiai-user/health.json")).unwrap()).unwrap()
    };
    lab.call(&["health", "enable", "--to", "@ops"]);
    health.until(|| state()["last"].is_object());
    let first = lab.call(&["health", "status"]);
    assert!(first["last_alert"].is_null());
    let count = || {
        db.query_row(
            "SELECT COUNT(*) FROM hiai_message_kinds WHERE kind='alert'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    db.execute_batch(
        "INSERT INTO peers VALUES
         ('codex:aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa','codex','idle',1,'hook'),
         ('agy:bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb','agy','idle',1,'hook')",
    )
    .unwrap();
    // Match Store::traffic_changed: replacing an empty marker generates
    // an event even when a zero-length rewrite would be invisible.
    let wake = || {
        tempfile::NamedTempFile::new_in(lab.project.join(".hiai"))
            .unwrap()
            .persist(lab.project.join(".hiai/traffic.pulse"))
            .unwrap();
    };
    let fail = || {
        let id = Uuid::new_v4().to_string();
        db.execute("INSERT INTO messages(id,sender,dest,body,route,created) VALUES(?1,
              'codex:aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa','agy:bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb',
              'fixture body never forwarded','push_failed',?2)",params![id,now()]).unwrap();
        id
    };
    let transient = fail();
    wake();
    health.until(|| state()["last"]["live"]["waiting"] == 1);
    eprintln!("one incident is under observation");
    db.execute(
        "UPDATE messages SET read_at=? WHERE id=?",
        params![now(), transient],
    )
    .unwrap();
    wake();
    health.until(|| state()["last"]["live"]["waiting"] == 0);
    eprintln!("first incident recovered without an alert");
    assert_eq!(count(), 0);
    let sent = Instant::now();
    for _ in 0..3 {
        fail();
    }
    wake();
    health.until(|| state()["receipt"].is_object() && state()["pending"].is_null());
    assert!(sent.elapsed() >= Duration::from_millis(4700));
    let reported = lab.call(&["health", "status"]);
    assert_eq!(reported["realtime"]["issues"][0]["count"], 3);
    assert_eq!(reported["next_due_ms"], first["next_due_ms"]);
    assert_eq!(reported["last"]["checked_ms"], first["last"]["checked_ms"]);
    assert_eq!(count(), 1);
    let (recipient,body):(String,String)=db.query_row(
        "SELECT m.dest,m.body FROM messages m JOIN hiai_message_kinds k ON k.message_id=m.id WHERE k.kind='alert'",[],
        |r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(recipient, format!("codex:{dest}"));
    assert!(!body.contains("fixture body") && !body.contains(&transient));
    assert!(body.contains('3'));
    // Restart with the exact same incident and an unresolved self-alert.
    lab.call(&["daemon", "restart"]);
    assert_eq!(
        lab.call(&["health", "status"])["next_due_ms"],
        first["next_due_ms"]
    );
    assert_eq!(count(), 1);
    eprintln!(
        "isolated 3-failure burst confirmed in {} ms",
        reported["last_alert"]["at_ms"].as_i64().unwrap()
            - db.query_row(
                "SELECT min(created) FROM messages WHERE route='push_failed' AND read_at IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap()
    );
}

struct Page {
    child: Child,
    host: String,
    key: String,
}
impl Page {
    fn start(lab: &Lab, args: &[&str]) -> Self {
        let mut child = lab
            .cmd()
            .args(args)
            .arg("--no-open")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let (host, key) = line
            .trim()
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .split_once("/#")
            .unwrap();
        Self {
            child,
            host: format!("127.0.0.1:{host}"),
            key: key.to_owned(),
        }
    }
    fn request(&self, path: &str, payload: Value, key: bool) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.host).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(26)))
            .unwrap();
        let method = if payload.is_null() { "GET" } else { "POST" };
        let body = if payload.is_null() {
            String::new()
        } else {
            payload.to_string()
        };
        let token = if key { &self.key } else { "invalid" };
        write!(stream,"{method} /api/{path} HTTP/1.1\r\nHost: {}\r\nOrigin: http://{}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",self.host,self.host,body.len()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, data) = raw.split_once("\r\n\r\n").unwrap();
        (
            head.split_ascii_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap(),
            serde_json::from_str(data).unwrap_or(Value::Null),
        )
    }
    fn close(mut self) {
        assert_eq!(self.request("stop", json!({}), true).0, 200);
        assert!(self.child.wait().unwrap().success());
    }
}
impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn only_an_authenticated_global_manager_can_control_the_daemon() {
    let lab = Lab::new();
    let page = Page::start(&lab, &["ui", "--all"]);
    let start = json!({"op":"start"});
    assert_eq!(
        page.request("projects", Value::Null, true).1["daemon"]["state"],
        "stopped"
    );
    assert_eq!(page.request("daemon", start.clone(), false).0, 403);
    assert!(page.request("daemon", json!({"op":"autostart"}), true).0 >= 400);
    assert!(
        page.request("daemon", json!({"op":"start","args":"anything"}), true)
            .0
            >= 400
    );
    assert!(!lab.service().exists());
    let local = Page::start(&lab, &["--project", ".", "ui"]);
    let board = Page::start(&lab, &["board"]);
    assert_eq!(local.request("daemon", start.clone(), true).0, 403);
    assert!(
        local
            .request("projects", Value::Null, true)
            .1
            .get("daemon")
            .is_none()
    );
    assert!(board.request("daemon", start.clone(), true).0 >= 400);
    assert!(!lab.service().exists());
    let (code, launched) = page.request("daemon", start.clone(), true);
    assert_eq!(code, 200, "{launched}");
    assert_eq!(launched["running"], true);
    let another = Page::start(&lab, &["ui", "--all"]);
    let other = another.request("projects", Value::Null, true).1;
    assert_eq!(other["daemon"]["pid"], launched["pid"]);
    assert!(!other["daemon"].to_string().contains("generation"));
    page.close();
    assert_eq!(lab.status()["pid"], launched["pid"]);
    let restarted = another.request("daemon", json!({"op":"restart"}), true);
    assert_eq!(restarted.0, 200, "{restarted:?}");
    assert_ne!(restarted.1["pid"], launched["pid"]);
    assert_eq!(
        another.request("daemon", json!({"op":"stop"}), true).1["state"],
        "stopped"
    );
    another.close();
}

#[test]
fn headless_monitor_recovers_durable_mail_and_checks_health_without_ui() {
    let lab = Lab::new();
    let stub = lab.home.join("codex.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/notify.rs");
    assert!(
        Command::new("rustc")
            .arg("--edition=2024")
            .arg(source)
            .arg("-o")
            .arg(&stub)
            .status()
            .unwrap()
            .success()
    );
    let launch = || {
        decode(
            lab.cmd()
                .env("CODEX_APP_RUNTIME_CLI_PATH", &stub)
                .args(["daemon", "start"])
                .output()
                .unwrap(),
        )
    };
    // Startup precedes the first project; there is no browser to refresh subscriptions.
    let server = launch();
    assert_eq!(server["running"], true);
    let dest = lab.enrolled();
    let db = rusqlite::Connection::open(lab.project.join(".hiai/mail.sqlite3")).unwrap();
    db.execute(
        "UPDATE peers SET lifecycle='active' WHERE address=?",
        [format!("codex:{dest}")],
    )
    .unwrap();
    let health = Events::on(&lab.home.join(".hiai-user"), "health.json");
    let last = || -> Value {
        let raw = fs::read(lab.home.join(".hiai-user/health.json")).unwrap();
        serde_json::from_slice(&raw).unwrap()
    };
    let enabled = lab.call(&["health", "enable", "--to", "@ops"]);
    assert_eq!(enabled["runner"], "daemon");
    health.until(|| last()["last"].is_object());
    let checked = lab.call(&["health", "status"]);
    assert_eq!(checked["last"]["services"], json!({}));
    assert_eq!(checked["last"]["issues"], json!([]));
    assert_eq!(checked["realtime"]["active"], true);
    assert!(!lab.home.join("notice-count.txt").exists());
    let traffic = Events::on(&lab.project.join(".hiai"), "traffic.pulse");
    let push = |key: &str| {
        let receipt = lab.call(&["send", "@ops", "private-test-body", "--key", key]);
        assert_eq!(receipt["route"], "retry_pending", "{receipt}");
        receipt["id"].as_str().unwrap().to_owned()
    };
    let delivered = |id: &str| -> bool {
        db.query_row(
            "SELECT route='codex_queued' FROM messages WHERE id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    };
    let first = push("one");
    traffic.until(|| delivered(&first));
    // This fixture bound ops via whoami, without a desktop hook. Recovery
    // may deliver its old read reference, never promote it to a direct body
    // or manufacture a binding snapshot for ack.
    let reference = lab.user(&dest, &["status", &first]);
    assert_eq!(reference["delivery"]["mode"], "reference");
    assert!(reference["read_ms"].is_null());
    let denied = lab
        .cmd()
        .env("CODEX_THREAD_ID", &dest)
        .args(["ack", &first])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    let error = String::from_utf8_lossy(&denied.stderr);
    assert!(error.contains("旧消息请用 read"));
    assert!(!error.contains("private-test-body") && !error.contains("no such table"));
    assert!(lab.user(&dest, &["status", &first])["read_ms"].is_null());
    assert_eq!(lab.user(&dest, &["read", &first])["acknowledged"], true);
    assert_eq!(lab.call(&["daemon", "stop"])["running"], false);
    let second = push("during-stop");
    let seen = push("already-read");
    lab.user(&dest, &["read", &seen]);
    assert_ne!(launch()["pid"], server["pid"]);
    traffic.until(|| delivered(&second));
    let log = fs::read_to_string(lab.home.join("notice-count.txt")).unwrap();
    assert_eq!(log, format!("{dest} {first}\n{dest} {second}\n"));
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name='hiai_native_cues'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    let final_check = lab.call(&["health", "status"]);
    assert_eq!(
        final_check["last"]["checked_ms"],
        checked["last"]["checked_ms"]
    );
    assert_eq!(final_check["next_due_ms"], checked["next_due_ms"]);
    assert!(final_check["last_alert"].is_null());
}
fn decode(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn singleton_start_stop_restart_and_profile_isolation() {
    let lab = Lab::new();
    assert_eq!(lab.status()["state"], "stopped");
    assert!(!lab.home.join(".hiai-user").exists());
    for opts in [
        vec!["--project", ".", "daemon", "start"],
        vec![
            "--as",
            "codex:aaaaaaaa-1234-4aaa-8aaa-aaaaaaaaaaaa",
            "daemon",
            "start",
        ],
        vec!["daemon", "worker", "aaaaaaaa-1234-4aaa-8aaa-aaaaaaaaaaaa"],
    ] {
        assert!(!lab.cmd().args(opts).output().unwrap().status.success());
    }
    assert!(
        !lab.cmd()
            .env("HIAI_MANAGED_SESSION", "1")
            .args(["daemon", "start"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!lab.home.join(".hiai-user").exists());
    let starters: Vec<_> = (0..3)
        .map(|_| {
            lab.cmd()
                .args(["daemon", "start"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let results: Vec<_> = starters
        .into_iter()
        .map(|p| decode(p.wait_with_output().unwrap()))
        .collect();
    let current = lab.status();
    assert!(current["pid"].is_number());
    assert_eq!(current["supervised"], true);
    assert_eq!(current["version"], env!("CARGO_PKG_VERSION"));
    for result in results {
        assert_eq!(result["state"], "running");
        assert_eq!(result["pid"], current["pid"]);
    }
    let other = Lab::new();
    assert_eq!(other.status()["running"], false);
    assert_eq!(other.call(&["daemon", "stop"])["state"], "stopped");
    assert!(!other.home.join(".hiai-user").exists());
    let replacement = lab.call(&["daemon", "restart"]);
    assert_eq!(replacement["running"], true);
    assert_ne!(replacement["pid"], current["pid"]);
    assert_eq!(lab.call(&["daemon", "stop"])["state"], "stopped");
    assert_eq!(lab.status()["pid"], Value::Null);
    // A stale report, even one containing our own PID, cannot confer ownership.
    let path = lab.service().join("report.json");
    let mut report: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    report["worker"] = json!(std::process::id());
    fs::write(path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert_eq!(lab.call(&["daemon", "stop"])["running"], false);
    assert_eq!(lab.status()["state"], "stopped");
    report["failed"] = json!(true);
    report["restarts"] = json!(5);
    fs::write(
        lab.service().join("report.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    let failed = lab.status();
    assert_eq!(failed["state"], "unavailable");
    assert_eq!(failed["restarts"], 5);
    assert!(failed["pid"].is_null());
}

struct Events {
    _watcher: notify::RecommendedWatcher,
    rx: std::sync::mpsc::Receiver<()>,
}
impl Events {
    fn on(dir: &Path, name: &'static str) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut watcher = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
            if r.is_ok_and(|e| {
                !matches!(e.kind, notify::EventKind::Access(_))
                    && e.paths.iter().any(|p| {
                        p.ends_with(name)
                            || (name == "*.lease" && p.extension().is_some_and(|e| e == "lease"))
                    })
            }) {
                let _ = tx.try_send(());
            }
        })
        .unwrap();
        watcher
            .watch(dir, notify::RecursiveMode::NonRecursive)
            .unwrap();
        Self {
            _watcher: watcher,
            rx,
        }
    }
    #[track_caller]
    fn until(&self, mut ready: impl FnMut() -> bool) {
        self.during(Duration::from_secs(20), &mut ready)
    }
    #[track_caller]
    fn during(&self, limit: Duration, mut ready: impl FnMut() -> bool) {
        let end = Instant::now() + limit;
        while !ready() {
            if self
                .rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .is_err()
            {
                assert!(ready(), "expected event was not committed");
                break;
            }
        }
    }
}
#[test]
fn a_workbench_yields_hourly_checks_and_takes_them_back_without_resetting_the_clock() {
    let lab = Lab::new();
    lab.enrolled();
    lab.call(&["daemon", "start"]);
    let ports = Events::on(&lab.service(), "*.lease");
    let page = Page::start(&lab, &["ui", "--all"]);
    let leases = || {
        fs::read_dir(lab.service())
            .unwrap()
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "lease"))
            .count()
    };
    // The management socket being ready does not guarantee the UI task has
    // already registered its ephemeral lease. Check it before enabling.
    ports.until(|| leases() > 0);
    let change = Events::on(&lab.home.join(".hiai-user"), "health.json");
    let checked = || -> bool {
        let status: Value =
            serde_json::from_slice(&fs::read(lab.home.join(".hiai-user/health.json")).unwrap())
                .unwrap();
        status["last"]["checked_ms"].is_number()
    };
    lab.call(&["health", "enable", "--to", "@ops"]);
    change.until(checked);
    let current = lab.call(&["health", "status"]);
    assert_eq!(current["runner"], "daemon");
    assert_eq!(
        current["last"]["services"],
        json!({"workbench":true,"board":true})
    );
    lab.call(&["daemon", "stop"]);
    let fallback = lab.call(&["health", "status"]);
    assert_eq!(fallback["runner"], "ui --all");
    assert_eq!(fallback["realtime"]["active"], false);
    assert_eq!(fallback["next_due_ms"], current["next_due_ms"]);
    lab.call(&["health", "disable"]);
    lab.call(&["health", "enable", "--to", "@ops"]);
    change.until(checked);
    let resumed = lab.call(&["health", "status"]);
    assert_eq!(
        resumed["last"]["services"],
        json!({"workbench":true,"board":true})
    );
    page.close();
}

#[test]
#[ignore = "two real delivery confirmation deadlines (about 2 minutes)"]
fn real_deadlines_do_not_require_followup_mail() {
    use rusqlite::{Connection, params};
    let lab = Lab::new();
    let ops = lab.enrolled();
    lab.call(&["daemon", "start"]);
    let watch = Events::on(&lab.home.join(".hiai-user"), "health.json");
    let saved = || -> Value {
        serde_json::from_slice(&fs::read(lab.home.join(".hiai-user/health.json")).unwrap()).unwrap()
    };
    lab.call(&["health", "enable", "--to", "@ops"]);
    watch.until(|| saved()["last"].is_object());
    let baseline = saved()["last"]["checked_ms"].clone();
    let db = Connection::open(lab.project.join(".hiai/mail.sqlite3")).unwrap();
    db.execute_batch(
        "INSERT INTO peers VALUES
        ('codex:cccccccc-cccc-4ccc-8ccc-cccccccccccc','codex','idle',1,'hook'),
        ('agy:dddddddd-dddd-4ddd-8ddd-dddddddddddd','agy','idle',1,'hook')",
    )
    .unwrap();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for route in ["push_failed", "retry_pending"] {
        db.execute(
            "INSERT INTO messages(id,sender,dest,body,route,created) VALUES(?1,
            'codex:cccccccc-cccc-4ccc-8ccc-cccccccccccc','agy:dddddddd-dddd-4ddd-8ddd-dddddddddddd',
            'isolated failure',?2,?3)",
            params![Uuid::new_v4().to_string(), route, at],
        )
        .unwrap();
    }
    tempfile::NamedTempFile::new_in(lab.project.join(".hiai"))
        .unwrap()
        .persist(lab.project.join(".hiai/traffic.pulse"))
        .unwrap();
    let mut last = Value::Null;
    for (n, delay) in [(1, 60_000_i64), (2, 120_000)] {
        watch.during(Duration::from_secs(84), || {
            let s = saved();
            s["pending"].is_null()
                && s["receipt"]["message_id"].is_string()
                && s["receipt"]["message_id"] != last
        });
        let s = saved();
        last = s["receipt"]["message_id"].clone();
        let elapsed = s["receipt"]["at_ms"].as_i64().unwrap() - at;
        assert!((delay..delay + 18_000).contains(&elapsed), "{elapsed}");
        assert_eq!(s["last"]["checked_ms"], baseline);
        assert_eq!(s["last"]["live"]["issues"][0]["count"], n);
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages m JOIN hiai_message_kinds k ON m.id=k.message_id
            WHERE m.dest=? AND k.kind='alert'",
                [format!("codex:{ops}")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, n);
        eprintln!("event confirmation {n} after {elapsed} ms");
    }
}
