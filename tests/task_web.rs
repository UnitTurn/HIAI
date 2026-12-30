//! Isolated operator and board origins. Use only fresh synthetic hook identities.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;

fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.env_clear().current_dir(home);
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
        "PATH",
        "TMPDIR",
    ] {
        cmd.env(key, home);
    }
    cmd.env("CODEX_HOME", home.join("codex"))
        .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("missing/codex.exe"));
    cmd
}

struct Lab {
    child: Child,
    _worker: fs::File,
    home: tempfile::TempDir,
    ui: Origin,
}
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
struct Origin {
    address: String,
    access: String,
}
impl Origin {
    fn from(value: &str) -> Self {
        let (address, access) = value
            .trim()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        assert!(address.starts_with("127.0.0.1:") && !access.is_empty());
        Self {
            address: address.into(),
            access: access.into(),
        }
    }
    fn request(
        &self,
        path: &str,
        project: &str,
        data: Value,
        auth: &str,
        origin: bool,
    ) -> (u16, Value) {
        let mut s = TcpStream::connect(&self.address).unwrap();
        // An isolated Windows profile may need extra time to initialize
        // its first registration while the workspace is compiling.
        let timeout = if path == "/api/project" { 60 } else { 30 };
        s.set_read_timeout(Some(Duration::from_secs(timeout)))
            .unwrap();
        let (method, body) = if data.is_null() {
            ("GET", String::new())
        } else {
            ("POST", data.to_string())
        };
        let mut h = String::new();
        if origin {
            h.push_str(&format!("Origin: http://{}\r\n", self.address));
        }
        if !project.is_empty() {
            h.push_str(&format!("X-HIAI-Project: {project}\r\n"));
        }
        if !auth.is_empty() {
            h.push_str(&format!("Authorization: Bearer {auth}\r\n"));
        }
        write!(s,"{method} {path} HTTP/1.1\r\nHost: {}\r\n{h}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",self.address,body.len()).unwrap();
        let mut wire = String::new();
        s.read_to_string(&mut wire)
            .unwrap_or_else(|e| panic!("fixture {method} {path}: {e}"));
        let (head, raw) = wire.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        if status == 200
            && (path.starts_with("/api/tasks")
                || path.starts_with("/api/coord")
                || path == "/api/escalation")
        {
            assert!(
                head.to_ascii_lowercase()
                    .contains("cache-control: no-store")
            );
        }
        let value = if path == "/delivery.js" && status == 200 {
            assert!(
                head.to_ascii_lowercase()
                    .contains("content-type: text/javascript")
            );
            Value::String(raw.to_owned())
        } else {
            serde_json::from_str(raw).unwrap_or(Value::Null)
        };
        (status, value)
    }
    fn api(&self, path: &str, project: &str, data: Value) -> (u16, Value) {
        self.request(path, project, data, &self.access, true)
    }
    fn ok(&self, path: &str, project: &str, data: Value) -> Value {
        let (code, out) = self.api(path, project, data);
        assert_eq!(code, 200, "{path}: {}", out["error"]);
        out
    }
}
impl Lab {
    fn start() -> Self {
        let base = std::env::var_os("HIAI_WEB_TEST_DIR")
            .map(std::path::PathBuf::from)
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
        let home = tempfile::tempdir_in(base).unwrap();
        // Own a synthetic worker lease in the disposable profile. HTTP
        // commits enqueue notices; no host dispatch or retry worker runs.
        let dir = home.path().join(".hiai-user/daemon");
        fs::create_dir_all(&dir).unwrap();
        let worker = fs::File::create(dir.join("worker.lock")).unwrap();
        worker.try_lock().unwrap();
        let generation = Uuid::new_v4();
        fs::write(
            dir.join("intent.json"),
            json!({"generation":generation,"wanted":true}).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("report.json"),
            json!({"generation":generation,"version":env!("CARGO_PKG_VERSION"),
            "worker":42,"supervisor":43,"since_ms":1,"restarts":0,"failed":false})
            .to_string(),
        )
        .unwrap();
        let mut child = cli(home.path())
            .args(["ui", "--all", "--no-open"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ui = Origin::from(&line);
        Self {
            child,
            home,
            ui,
            _worker: worker,
        }
    }
    fn team(&self, name: &str) -> String {
        self.team_seat(name).0
    }
    fn team_seat(&self, name: &str) -> (String, Uuid) {
        let (id, _, dev) = self.team_pair(name);
        (id, dev)
    }
    fn team_pair(&self, name: &str) -> (String, Uuid, Uuid) {
        let parent = self.home.path();
        let id = self.ui.ok(
            "/api/project",
            "",
            json!({"op":"create","parent":parent,"name":name,"template":"development"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let root = parent.join(name);
        fs::write(root.join("team.toml"),"version=1\n[team]\nname='Demo'\n[[members]]\nrole='lead'\nharness='codex'\nmode='existing'\ninstructions='Synthetic'\n[[members]]\nrole='dev'\nharness='codex'\nmode='existing'\ninstructions='Synthetic'\nskills=['File Skill']\ncapacity=6\n").unwrap();
        let lead = Uuid::new_v4();
        let dev = Uuid::new_v4();
        for (role, uid) in [("lead", lead), ("dev", dev)] {
            let mut proc = cli(parent)
                .arg("--project")
                .arg(&root)
                .args(["hook", "codex"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let event = json!({"session_id":uid,"hook_event_name":"SessionStart","cwd":root});
            proc.stdin
                .take()
                .unwrap()
                .write_all(event.to_string().as_bytes())
                .unwrap();
            assert!(proc.wait().unwrap().success());
            assert!(
                cli(parent)
                    .arg("--project")
                    .arg(&root)
                    .args(["team", "bind", role, &format!("codex:{uid}")])
                    .stdout(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        assert!(
            cli(parent)
                .arg("--project")
                .arg(&root)
                .args(["team", "up"])
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        (id, lead, dev)
    }
}
const TASKS: &str = "/api/tasks";
const COORD: &str = "/api/coord";

#[test]
fn escalation_only_projects_the_current_operations_grant() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let path = "/api/escalation";
    let board = Origin::from(
        ui.ok("/api/board-link", "", Value::Null)["url"]
            .as_str()
            .unwrap(),
    );
    let (ops, _, dev) = lab.team_pair("operations");
    let other = lab.team("private-source");
    let snapshot = |id: &str| ui.ok(path, id, Value::Null);
    assert_eq!(snapshot(&ops), json!({"project_id":ops,"escalation":null}));
    assert_eq!(ui.request(path, &ops, Value::Null, "", true).0, 403);
    assert_eq!(
        ui.request(path, &ops, Value::Null, &board.access, true).0,
        403
    );
    assert_eq!(ui.api(path, "", Value::Null).0, 400);
    assert_eq!(
        ui.api(
            path,
            &format!("{ops}\r\nX-HIAI-Project: {other}"),
            Value::Null
        )
        .0,
        400
    );
    assert_eq!(ui.api(path, &ops, json!({})).0, 405);
    for asset in [path, "/escalation.js", "/escalation.css"] {
        assert_eq!(board.api(asset, "", Value::Null).0, 404);
    }

    // Only inert declarations inside the synthetic team. No host config or
    // executable is installed. This keeps the production hooks_ok check real.
    let root = lab.home.path().join("operations");
    let base = format!("fixture-only --project \"{}\"", root.display());
    let mut config = json!({"hooks":{}});
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PostToolUse",
        "Stop",
        "Interrupt",
        "SessionEnd",
    ] {
        let mut hooks = vec![json!({"type":"command","command":format!("{base} hook codex")})];
        if matches!(event, "UserPromptSubmit" | "PostToolUse") {
            hooks.push(json!({"type":"command","async":true,"command":format!("{base} hook codex --watch")}));
        }
        config["hooks"][event] = json!([{"hooks":hooks}]);
    }
    fs::create_dir_all(root.join(".codex")).unwrap();
    fs::write(root.join(".hiai/hook-origin.txt"), base).unwrap();
    fs::write(root.join(".codex/hooks.json"), config.to_string()).unwrap();
    let team = ui.ok("/api/state", &ops, Value::Null);
    let member = team["team"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "dev")
        .unwrap();
    let pin = &member["binding_token"];
    assert!(pin.is_string());
    let event = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    let message = Uuid::new_v4();
    let mut state = json!({
        "version":1,"from_ms":1000,"blocked":false,
        "target":{"role":"dev","address":format!("codex:{dev}"),"binding":pin,"project":ops},
        "last":{"checked_ms":7201000,"projects":2,"teams":2,"ready":2,"sleeping":0,"offline":0,
            "unread":11,"silent_unread":1,"services":{},"issues":[],
            "diagnostics":[{"private":"private-source"}],
            "escalation":{"last_hour_ms":7201000,"incidents":[{
                "id":event,"ticket":ticket,"message":message,"project":other,"code":"backlog",
                "state":"escalated","reason":"persistent","route":"delivery_unknown",
                "count":11,"rounds":2,"rows":[[58482,0]],"hourly":[58482],
                "first_ms":3601000,"last_ms":7201000,"closed_ms":null
            }]}
        }
    });
    let file = lab.home.path().join(".hiai-user/health.json");
    let save = |data: &Value| fs::write(&file, data.to_string()).unwrap();
    save(&state);
    assert_eq!(
        snapshot(&other),
        json!({"project_id":other,"escalation":null})
    );
    let out = snapshot(&ops);
    let view = &out["escalation"];
    assert_eq!(view["max_rounds"], 2);
    assert_eq!(view["escalated"], 1);
    assert_eq!(view["incidents"][0]["id"], json!(event));
    assert_eq!(view["incidents"][0]["route"], "delivery_unknown");
    assert_eq!(view["incidents"][0]["delivery_state"], "unknown");
    assert_eq!(view["incidents"][0]["receipt_state"], "unknown");
    // A pre.2 snapshot has no scheduled recheck or diagnosed cause.
    assert_eq!(view["incidents"][0]["retry_count"], 0);
    assert!(view["incidents"][0]["retry_at_ms"].is_null());
    assert!(view["incidents"][0]["blocked_reason"].is_null());
    for marker in [
        &other,
        &ticket.to_string(),
        &message.to_string(),
        &dev.to_string(),
        pin.as_str().unwrap(),
        "58482",
        "private-source",
        "message_id",
        "binding",
        "diagnostics",
        "hourly",
    ] {
        assert!(
            !out.to_string().contains(marker),
            "private data in management summary"
        );
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), state.to_string());
    for uri in ["/api/state", "/api/traffic", "/api/projects"] {
        assert!(
            !ui.ok(uri, &ops, Value::Null)
                .to_string()
                .contains(&event.to_string())
        );
    }
    // Two incidents may share one private ticket. Only their separate
    // event IDs and the public recovery information reach the operator.
    let mut recovery = state.clone();
    let rows = recovery["last"]["escalation"]["incidents"]
        .as_array_mut()
        .unwrap();
    let first = &mut rows[0];
    first["state"] = json!("blocked");
    first["lead"] = json!(vec![1u8; 32]);
    first["message"] = Value::Null;
    first["route"] = Value::Null;
    first["blocked_reason"] = json!("local_busy");
    first["retry_at_ms"] = json!(7250000);
    first["retry_count"] = json!(2);
    first["error"] = json!("private-error");
    let mut second = first.clone();
    second["id"] = json!(Uuid::new_v4());
    second["code"] = json!("offline");
    second["count"] = json!(1);
    rows.push(second);
    save(&recovery);
    let result = snapshot(&ops);
    assert_eq!(result["escalation"]["blocked"], 2);
    assert_eq!(result["escalation"]["max_rounds"], 2);
    let items = result["escalation"]["incidents"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0]["id"], items[1]["id"]);
    for item in items {
        assert_eq!(item["blocked_reason"], "local_busy");
        assert_eq!(item["retry_at_ms"], 7250000);
        assert_eq!(item["retry_count"], 2);
        assert!(item["route"].is_null());
        assert!(item["delivery_state"].is_null());
        for key in [
            "message_id",
            "ticket",
            "lead",
            "project",
            "rows",
            "hourly",
            "error",
        ] {
            assert!(item.get(key).is_none(), "{key} in recovery projection");
        }
    }
    assert!(!result.to_string().contains(&ticket.to_string()));
    assert!(!result.to_string().contains("private-error"));
    assert!(snapshot(&other)["escalation"].is_null());
    assert_eq!(board.api(path, "", Value::Null).0, 404);
    assert_eq!(fs::read_to_string(&file).unwrap(), recovery.to_string());

    let original = &mut recovery["last"]["escalation"]["incidents"][0];
    original["blocked_reason"] = json!("outcome_unknown");
    original["retry_at_ms"] = Value::Null;
    save(&recovery);
    let uncertain = snapshot(&ops);
    assert_eq!(
        uncertain["escalation"]["incidents"][0]["blocked_reason"],
        "outcome_unknown"
    );
    assert!(uncertain["escalation"]["incidents"][0]["retry_at_ms"].is_null());
    shared_escalation_receipts(&lab, &root, &file, recovery, &team);
    let incident = &mut state["last"]["escalation"]["incidents"][0];
    incident["state"] = json!("closed");
    incident["closed_ms"] = json!(7202000);
    incident["route"] = json!("private-source");
    save(&state);
    let closed = snapshot(&ops);
    assert_eq!(closed["escalation"]["active"], 0);
    assert_eq!(closed["escalation"]["closed"], 1);
    assert_eq!(closed["escalation"]["incidents"][0]["route"], "unknown");
    assert_eq!(
        closed["escalation"]["incidents"][0]["delivery_state"],
        "unknown"
    );
    state["target"]["binding"] = json!(Uuid::new_v4());
    save(&state);
    assert!(snapshot(&ops)["escalation"].is_null());
    state["target"]["binding"] = pin.clone();
    save(&state);
    ui.ok("/api/project", "", json!({"op":"detach","id":ops}));
    assert_eq!(ui.api(path, &ops, Value::Null).0, 400);
}

// Reuse the two synthetic events and the enrolled, disposable desktop from
// the grant test. There is just one operator alert for both events.
fn shared_escalation_receipts(lab: &Lab, root: &Path, file: &Path, mut state: Value, team: &Value) {
    let project = state["target"]["project"].as_str().unwrap().to_owned();
    let lead = team["team"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "lead")
        .unwrap();
    let address = lead["address"].as_str().unwrap();
    let peer = address.strip_prefix("codex:").unwrap();
    let run = |recipient: bool, args: &[&str]| {
        let mut cmd = cli(lab.home.path());
        if recipient {
            cmd.env("CODEX_THREAD_ID", peer);
        }
        let out = cmd.arg("--project").arg(root).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let rows = state["last"]["escalation"]["incidents"]
        .as_array_mut()
        .unwrap();
    let ticket = rows[0]["ticket"].as_str().unwrap().to_owned();
    let key = format!("hiai-health-lead-{ticket}");
    let sent = run(
        false,
        &[
            "send",
            "@lead",
            "private-test-alert",
            "--kind",
            "alert",
            "--no-push",
            "--key",
            &key,
        ],
    );
    let id = sent["id"].as_str().unwrap();
    let db = rusqlite::Connection::open_with_flags(
        root.join(".hiai/mail.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    // Model the original hook signal on this fixture only. The application
    // creates the grant, operator, recipient and message binding snapshots.
    assert_eq!(
        db.execute(
            "UPDATE messages SET route='hook_signal' WHERE id=? AND read_at IS NULL",
            [id]
        )
        .unwrap(),
        1
    );
    for row in rows {
        row["lead"] = json!({"project":project,"role":"lead","address":address,"binding":lead["binding_token"]});
        row["message"] = json!(id);
        row["route"] = json!("hook_signal");
        row["state"] = json!("escalated");
        row["blocked_reason"] = Value::Null;
        row["retry_at_ms"] = Value::Null;
    }
    let save = |value: &Value| fs::write(file, value.to_string()).unwrap();
    save(&state);
    let verify = |expected: [&str; 2]| {
        let before = fs::read(file).unwrap();
        let evidence = || {
            db.query_row(
                "SELECT route,read_at,(SELECT count(*) FROM messages) FROM messages WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .unwrap()
        };
        let original = evidence();
        let data = lab.ui.ok("/api/escalation", &project, Value::Null);
        let entries = data["escalation"]["incidents"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        for (item, status) in entries.iter().zip(expected) {
            assert_eq!(item["receipt_state"], status);
            assert_eq!(item["route"], "hook_signal");
            assert_eq!(item["delivery_state"], "pending");
            assert_eq!(item["state"], "escalated");
            assert!(item.get("message_id").is_none() && item.get("read_at").is_none());
        }
        let wire = data.to_string();
        for marker in [
            id,
            &ticket,
            peer,
            "private-test-alert",
            "private-test-reply",
        ] {
            assert!(!wire.contains(marker));
        }
        assert_eq!(original, evidence());
        assert_eq!(before, fs::read(file).unwrap());
        original.1
    };
    assert!(verify(["unread"; 2]).is_none());
    let ack = run(true, &["ack", id]);
    assert_eq!(
        verify(["read"; 2]).unwrap(),
        ack["read_ms"].as_i64().unwrap()
    );
    run(true, &["reply", id, "private-test-reply", "--no-push"]);
    verify(["replied"; 2]);
    state["last"]["escalation"]["incidents"][0]["message"] = json!(Uuid::new_v4());
    save(&state);
    verify(["unknown", "replied"]);
    state["last"]["escalation"]["incidents"][1]["lead"]["binding"] = json!(Uuid::new_v4());
    save(&state);
    verify(["unknown"; 2]);
}

#[test]
fn literal_dash_survives_web_send_and_native_relay() {
    use std::time::Instant;
    let lab = Lab::start();
    let ui = &lab.ui;
    let (project, lead, dev) = lab.team_pair("literal");
    let root = lab.home.path().join("literal");
    let state = || ui.ok("/api/state", &project, Value::Null);
    let revision = state()["team"]["revision"].clone();
    assert!(revision.is_string());
    let action = "/api/action";
    let send =
        json!({"action":"send","role":"dev","body":"-","revision":revision,"key":Uuid::new_v4()});
    let relay = json!({"action":"relay","role":"dev","to":"lead","body":"-","revision":revision,"key":Uuid::new_v4()});
    for body in [&send, &relay] {
        assert_eq!(ui.request(action, &project, body.clone(), "", true).0, 403);
        let mut old = body.clone();
        old["revision"] = json!("stale");
        assert_eq!(ui.api(action, &project, old).0, 400);
    }
    assert_eq!(state()["messages"], json!([]));

    // Real disposable hook listeners, not host queues. Synchronize on a
    // committed receiver lease before allowing the HTTP request to run.
    let dir = root.join(".hiai");
    let db = rusqlite::Connection::open_with_flags(
        dir.join("mail.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let watch = |uid: Uuid| {
        let mut hook = cli(lab.home.path())
            .arg("--project")
            .arg(&root)
            .args(["hook", "codex", "--watch", "--seconds", "15"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let event = json!({"cwd":root,"session_id":uid,"hook_event_name":"PostToolUse","turn_id":"synthetic-turn"});
        hook.stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let end = Instant::now() + Duration::from_secs(8);
        while !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM receivers WHERE address=? AND role='hook')",
                [format!("codex:{uid}")],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        {
            // A WAL commit need not generate a directory change on Windows.
            // Check only the disposable child's lease, never a live mailbox.
            assert!(
                hook.try_wait().unwrap().is_none(),
                "hook exited before arming"
            );
            assert!(Instant::now() < end, "hook did not arm");
            std::thread::sleep(Duration::from_millis(25));
        }
        hook
    };
    let receive = |hook: Child| {
        let out = hook.wait_with_output().unwrap();
        assert!(out.status.success());
        let cue: Value = serde_json::from_slice(&out.stdout).unwrap();
        let text = cue["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("hook packet");
        let packet: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(packet.as_array().unwrap().len(), 1);
        assert_eq!(packet[0]["mode"], "direct");
        packet[0].clone()
    };
    let submit = |body: &Value| ui.ok(action, &project, body.clone());
    let hook = watch(dev);
    let first = submit(&send);
    let item = receive(hook);
    assert_eq!(item["id"], first["id"]);
    assert_eq!(item["data"]["body"], "-");
    assert_eq!(submit(&send)["duplicate"], true);
    assert!(state()["messages"][0]["read_at"].is_null());
    let mut conflict = send.clone();
    conflict["body"] = json!("changed");
    assert_eq!(ui.api(action, &project, conflict).0, 400);

    let author = watch(dev);
    let recipient = watch(lead);
    let result = std::thread::scope(|scope| {
        let request = scope.spawn(|| submit(&relay));
        let draft = receive(author);
        assert!(draft["data"]["body"].as_str().unwrap().ends_with("\n-"));
        // The CLI alone resolves '-' via stdin. The first recipient supplies
        // the actual forwarded text, never the browser on the author's behalf.
        let mut reply = cli(lab.home.path())
            .arg("--project")
            .arg(&root)
            .env("CODEX_THREAD_ID", dev.to_string())
            .args(["reply", draft["id"].as_str().unwrap(), "-", "--no-push"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        reply.stdin.take().unwrap().write_all(b"-").unwrap();
        let out = reply.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        let result = request.join().unwrap();
        assert_eq!(result["source_message"], answer["id"]);
        result
    });
    assert_eq!(result["state"], "forwarded");
    let forwarded = receive(recipient);
    assert_eq!(forwarded["id"], result["message_id"]);
    assert_eq!(forwarded["data"]["body"], "-");
    assert_eq!(submit(&relay)["duplicate"], true);
    let view = state();
    let rows = view["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3]["from"], "dev");
    assert_eq!(rows[3]["to"], "lead");
    assert_eq!(rows[3]["body"], "-");
    let traffic = ui.ok("/api/traffic", &project, Value::Null);
    assert!(
        traffic["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m.get("body").is_none() && m.get("id").is_none())
    );
}

#[test]
fn delivery_state_is_scoped_to_visible_rows_with_independent_receipts() {
    use rusqlite::{Connection, OpenFlags, params};
    let lab = Lab::start();
    let ui = &lab.ui;
    let board = Origin::from(
        ui.ok("/api/board-link", "", Value::Null)["url"]
            .as_str()
            .unwrap(),
    );
    let (a, dev) = lab.team_seat("delivery-main");
    let b = lab.team("delivery-old");
    // A second project header must never be silently resolved to the first.
    let ambiguous = format!("{a}\r\nX-HIAI-Project: {b}");
    for path in [
        "/api/state",
        "/api/stats",
        "/api/usage",
        TASKS,
        COORD,
        "/api/discuss",
    ] {
        assert_eq!(ui.api(path, &ambiguous, Value::Null).0, 400, "{path}");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // Only the real send path can pin the grant and original hook binding.
    // Keep the mixed packet presentation synthetic, with no host dispatch.
    let root = lab.home.path().join("delivery-main");
    let sent = cli(lab.home.path())
        .arg("--project")
        .arg(&root)
        .args(["send", "@dev", "direct-sample", "--no-push"])
        .output()
        .unwrap();
    assert!(sent.status.success(), "{sent:?}");
    let sent: Value = serde_json::from_slice(&sent.stdout).unwrap();
    assert_eq!(sent["route"], "stored");
    let direct = sent["id"].as_str().unwrap().to_owned();
    let prefetched = Uuid::new_v4().to_string();
    let reference = Uuid::new_v4().to_string();
    let hidden = Uuid::new_v4().to_string();
    // The only databases opened here belong to this test's two fresh teams.
    let fixture = |name: &str| {
        let path = lab
            .home
            .path()
            .join(name)
            .join(".hiai/mail.sqlite3")
            .canonicalize()
            .unwrap();
        assert!(path.starts_with(lab.home.path().canonicalize().unwrap()));
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        db.busy_timeout(Duration::from_secs(8)).unwrap();
        db
    };
    let db = fixture("delivery-main");
    let legacy = fixture("delivery-old");
    let put = |db: &Connection, id: &str, body: &str, internal: bool| {
        db.execute(
            "INSERT INTO messages(id,sender,dest,body,route,created,notice_at)
         SELECT ?1,CASE WHEN ?2 THEN (SELECT address FROM hiai_native_roles WHERE role='lead')
             ELSE (SELECT operator FROM hiai_team_runtime WHERE singleton=1) END,
             (SELECT address FROM hiai_native_roles WHERE role='dev'),?3,'hook_notice',?4,?4",
            params![id, internal, body, now],
        )
        .unwrap();
    };
    assert_eq!(
        db.execute(
            "UPDATE messages SET route='hook_notice',notice_at=created
             WHERE id=? AND route='stored' AND notice_at IS NULL AND read_at IS NULL",
            [&direct],
        )
        .unwrap(),
        1
    );
    put(&db, &prefetched, "prefetch-sample", false);
    put(&db, &hidden, "hidden-sample", true);
    put(&db, &reference, "reference-sample", false);
    put(&legacy, &direct, "other-sample", false);
    legacy
        .execute(
            "UPDATE messages SET route='untrusted-sample' WHERE id=?",
            [&direct],
        )
        .unwrap();
    let before = ui.ok("/api/state", &a, Value::Null);
    assert_eq!(before["messages"].as_array().unwrap().len(), 3);
    assert!(before["messages"][0].get("delivery").is_none());
    db.execute_batch("CREATE TABLE IF NOT EXISTS hiai_delivery_meta(
        message_id TEXT PRIMARY KEY,mode TEXT NOT NULL,batch_size INTEGER NOT NULL,truncated INTEGER NOT NULL
    ) WITHOUT ROWID;").unwrap();
    for (id, mode, size, cut) in [
        (&direct, "direct", 3, false),
        (&prefetched, "prefetch", 3, true),
        (&hidden, "direct", 3, false),
        (&reference, "reference", 1, false),
    ] {
        db.execute(
            "INSERT INTO hiai_delivery_meta(message_id,mode,batch_size,truncated) VALUES(?,?,?,?)",
            params![id, mode, size, cut],
        )
        .unwrap();
    }
    let current = ui.ok("/api/state", &a, Value::Null);
    let rows = current["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0]["delivery"],
        json!({"mode":"direct","batch_size":3,"truncated":false})
    );
    assert_eq!(
        rows[1]["delivery"],
        json!({"mode":"prefetch","batch_size":3,"truncated":true})
    );
    assert_eq!(
        rows[2]["delivery"],
        json!({"mode":"reference","batch_size":1,"truncated":false})
    );
    assert!(
        rows.iter()
            .all(|m| m["read_at"].is_null() && m["route"] == "hook_notice")
    );
    assert!(
        !current.to_string().contains(&hidden) && !current.to_string().contains("hidden-sample")
    );
    let receive = |op: &str, id: &str| {
        cli(lab.home.path())
            .arg("--project")
            .arg(&root)
            .env("CODEX_THREAD_ID", dev.to_string())
            .args([op, id])
            .output()
            .unwrap()
    };
    // Display metadata alone cannot authorize an ID-only receipt.
    let denied = receive("ack", &reference);
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("旧消息请用 read"),
        "{denied:?}"
    );
    let receipt = receive("ack", &direct);
    assert!(receipt.status.success(), "{receipt:?}");
    let ack: Value = serde_json::from_slice(&receipt.stdout).unwrap();
    assert_eq!(ack["acknowledged"], true);
    assert_eq!(ack["duplicate"], false);
    assert!(ack["read_ms"].as_i64().unwrap() >= now);
    let updated = ui.ok("/api/state", &a, Value::Null);
    assert_eq!(updated["messages"][0]["read_at"], ack["read_ms"]);
    assert!(updated["messages"][1]["read_at"].is_null());
    assert!(updated["messages"][2]["read_at"].is_null());
    let opened = receive("read", &reference);
    assert!(opened.status.success(), "{opened:?}");
    let read: Value = serde_json::from_slice(&opened.stdout).unwrap();
    assert_eq!(read["acknowledged"], true);
    assert_eq!(read["body"], "reference-sample");
    assert!(read["read_ms"].as_i64().unwrap() >= now);
    let after_read = ui.ok("/api/state", &a, Value::Null);
    assert_eq!(after_read["messages"][0]["read_at"], ack["read_ms"]);
    assert!(after_read["messages"][1]["read_at"].is_null());
    assert_eq!(after_read["messages"][2]["read_at"], read["read_ms"]);
    let other = ui.ok("/api/state", &b, Value::Null);
    assert_eq!(other["messages"][0]["body"], "other-sample");
    assert_eq!(other["messages"][0]["route"], "unknown");
    assert!(!other.to_string().contains("untrusted-sample"));
    assert!(other["messages"][0].get("delivery").is_none());
    let has_meta: bool = legacy
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_delivery_meta')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !has_meta,
        "inspecting the legacy store created a delivery table"
    );
    assert_eq!(
        ui.request("/api/state", &a, Value::Null, &board.access, true)
            .0,
        403
    );
    assert_eq!(board.api("/api/state", "", Value::Null).0, 404);
    let traffic = ui.ok("/api/traffic", &a, Value::Null).to_string();
    assert!(!traffic.contains("batch_size") && !traffic.contains("direct-sample"));
    let roster = board.ok("/api/board", "", Value::Null);
    let mut visible_edges = 0;
    for team in roster["teams"].as_array().unwrap() {
        let view = board.ok(
            "/api/board/traffic",
            team["id"].as_str().unwrap(),
            Value::Null,
        );
        let wire = view.to_string();
        for marker in [
            "delivery",
            "truncated",
            "batch_size",
            "-sample",
            direct.as_str(),
            hidden.as_str(),
        ] {
            assert!(
                !wire.contains(marker),
                "unexpected management data on board"
            )
        }
        for edge in view["messages"].as_array().unwrap() {
            visible_edges += 1;
            assert!(
                edge.as_object()
                    .unwrap()
                    .keys()
                    .all(|k| matches!(k.as_str(), "seq" | "ts" | "from" | "to" | "fail"))
            );
        }
    }
    assert!(
        visible_edges >= 3,
        "the privacy check must exercise actual edges"
    );
}

#[test]
fn coord_web_enforces_read_and_write_boundaries() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let board = Origin::from(
        ui.ok("/api/board-link", "", Value::Null)["url"]
            .as_str()
            .unwrap(),
    );
    let read = "/api/coord?op=events";
    for path in ["/coord.js", "/coord.css"] {
        assert_eq!(board.api(path, "", Value::Null).0, 404);
        assert_eq!(ui.api(path, "", Value::Null).0, 200);
    }
    for (path, body) in [(read, Value::Null), (COORD, json!({"op":"answer"}))] {
        assert_eq!(ui.request(path, "", body.clone(), "", true).0, 403);
        assert_eq!(
            ui.request(path, "", body.clone(), &board.access, true).0,
            403
        );
        let expected = if body.is_null() { 404 } else { 403 };
        assert_eq!(board.api(path, "", body).0, expected);
    }
    assert_eq!(ui.request(COORD, "", json!({}), &ui.access, false).0, 403);
    assert_eq!(ui.api(read, "", Value::Null).0, 400);
    let (a, dev) = lab.team_seat("coord-main");
    let b = lab.team("coord-other");
    let remember = json!({"op":"remember","scope":"project","key":"store","title":"项目参考","text":"样本🔖","source":"test"});
    for key in ["actor", "role_id", "project_id", "address", "as", "allowed"] {
        let mut bogus = remember.clone();
        bogus[key] = json!("dev");
        assert_eq!(ui.api(COORD, &a, bogus).0, 400)
    }
    for q in [
        "op=report",
        "op=events&wait=3",
        "op=events&op=context",
        "op=memories&actor=dev",
    ] {
        assert_eq!(ui.api(&format!("{COORD}?{q}"), &a, Value::Null).0, 400)
    }
    let item = ui.ok(COORD, &a, remember.clone());
    assert_eq!(item["actor"], "operator");
    assert_eq!(item["project_id"], a);
    assert_eq!(ui.ok(COORD, &a, remember)["duplicate"], true);
    let id = item["memory"]["id"].as_str().unwrap();
    let chain = format!("{COORD}?op=history&id={id}");
    assert!(ui.api(&chain, &b, Value::Null).0 >= 400);
    let found = ui.ok(
        "/api/coord?op=memories&query=%E6%A0%B7%E6%9C%AC&limit=1",
        &a,
        Value::Null,
    );
    assert_eq!(found["memories"][0]["id"], id);
    let revise = json!({"op":"revise","id":id,"version":1,"title":"updated","source":"test","text":"updated sample","key":"replace"});
    ui.ok(COORD, &a, revise.clone());
    let mut old = revise;
    old["key"] = json!("outdated");
    assert_eq!(ui.api(COORD, &a, old).0, 409);
    assert_eq!(
        ui.ok(&chain, &a, Value::Null)["memories"][0]["state"],
        "superseded"
    );
    ui.ok(
        COORD,
        &a,
        json!({"op":"revoke","id":id,"version":2,"reason":"outdated","key":"revoke"}),
    );
    let revoked = ui.ok(&chain, &a, Value::Null);
    for m in revoked["memories"].as_array().unwrap() {
        assert_eq!(m["state"], "revoked");
        assert!(m["text"].is_null() && m["source"].is_null() && m["title"].is_null());
    }
    let created = ui.ok(
        TASKS,
        &a,
        json!({"op":"create","to":"@dev","title":"合成任务","criteria":"合成依据","key":"assign"}),
    );
    let task = created["task"]["id"].as_str().unwrap();
    let index = ui.ok("/api/tasks?view=coord", &a, Value::Null);
    assert_eq!(index["tasks"][0]["id"], task);
    for hidden in ["criteria", "context", "result", "evidence", "handoff"] {
        assert!(index["tasks"][0].get(hidden).is_none());
    }
    // This peer exists only in the temporary fixture, never in the real host.
    let apply = |domain: &str, body: Value| {
        let mut child = cli(lab.home.path())
            .arg("--project")
            .arg(lab.home.path().join("coord-main"))
            .env("CODEX_THREAD_ID", dev.to_string())
            .args([domain, "apply", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let start = apply(
        "task",
        json!({"op":"start","id":task,"version":created["task"]["version"],"key":"start"}),
    );
    let version = &start["task"]["version"];
    let report = json!({"op":"report","kind":"decision","task_id":task,"summary":"选定验收范围","version":version,"key":"decision"});
    assert_eq!(ui.api(COORD, &a, report.clone()).0, 400);
    assert_eq!(
        ui.api(
            COORD,
            &a,
            json!({"op":"rollup","key":"forbidden","task_id":task,"version":version})
        )
        .0,
        400
    );
    apply("coord", report);
    let pending = "/api/coord?op=reports&pending=true";
    let queue = ui.ok(pending, &a, Value::Null);
    let entry = &queue["reports"][0];
    assert_eq!(entry["to"], "operator");
    assert_eq!(entry["allowed"], json!(["answer"]));
    assert_eq!(ui.ok(pending, &b, Value::Null)["reports"], json!([]));
    let tiny = ui.ok(
        &format!("{COORD}?op=context&task_id={task}&budget=1"),
        &a,
        Value::Null,
    );
    assert_eq!(tiny["used"], 1);
    assert_eq!(
        tiny["sections"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        1
    );
    assert!(tiny["partial"] == true);
    let answer = json!({"op":"answer","id":entry["id"],"version":entry["version"],"answer":"保留样本","key":"resolve"});
    assert!(ui.api(COORD, &b, answer.clone()).0 >= 400);
    let posted = ui.ok(COORD, &a, answer.clone());
    assert_eq!(posted["report"]["state"], "answered");
    assert_eq!(ui.ok(COORD, &a, answer)["duplicate"], true);
    assert_eq!(ui.ok(pending, &a, Value::Null)["reports"], json!([]));
    let detail = ui.ok(
        &format!("{COORD}?op=reports&task_id={task}"),
        &a,
        Value::Null,
    );
    assert_eq!(detail["task"]["version"], *version);
    let first = ui.ok("/api/coord?op=events&limit=1", &a, Value::Null);
    let cursor = first["next_after"].as_u64().unwrap();
    let next = ui.ok(
        &format!("{COORD}?op=events&after={cursor}"),
        &a,
        Value::Null,
    );
    assert!(next["events"][0]["seq"].as_u64().unwrap() > cursor);
    for response in [&next, &posted, &detail, &tiny] {
        let raw = response.to_string();
        for field in [
            "codex:",
            "binding_token",
            "address",
            "notice_ids",
            "grant_id",
        ] {
            assert!(!raw.contains(field))
        }
    }
    ui.ok("/api/project", "", json!({"op":"detach","id":a}));
    assert!(ui.api(read, &a, Value::Null).0 >= 400)
}

#[test]
fn tasks_are_operator_only_and_never_on_the_anonymous_origin() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let board = Origin::from(
        ui.ok("/api/board-link", "", Value::Null)["url"]
            .as_str()
            .unwrap(),
    );
    let write = json!({"op":"create","key":"fresh","title":"test","to":"@dev","criteria":"test"});
    for data in [Value::Null, write.clone()] {
        assert_eq!(ui.request(TASKS, "", data.clone(), "", true).0, 403);
        assert_eq!(
            ui.request(TASKS, "", data.clone(), &board.access, true).0,
            403
        );
        assert_ne!(board.api(TASKS, "", data.clone()).0, 200);
        assert_eq!(ui.api(TASKS, "", data).0, 400);
    }
    assert_eq!(ui.request(TASKS, "", write, &ui.access, false).0, 403);
    let script = ui.ok("/delivery.js", "", Value::Null);
    let script = script.as_str().unwrap();
    assert!(script.contains(include_str!("../ui/delivery-status.json")));
    assert!(script.contains("const Delivery = createDeliveryView("));
    assert_eq!(board.api("/delivery.js", "", Value::Null).0, 404);
    assert_eq!(board.api("/delivery-status.json", "", Value::Null).0, 404);
    for resource in ["/tasks.js", "/tasks.css", "/collab.js", "/collab.css"] {
        assert_eq!(board.api(resource, "", Value::Null).0, 404);
        assert_eq!(ui.api(resource, "", Value::Null).0, 200);
    }
    for path in ["/api/capabilities", "/api/discuss"] {
        for data in [Value::Null, json!({"op":"create","key":"x"})] {
            assert_eq!(ui.request(path, "", data.clone(), "", true).0, 403);
            assert_eq!(
                ui.request(path, "", data.clone(), &board.access, true).0,
                403
            );
            // The board rejects POST before routing, GET has no such route.
            let expected = if data.is_null() { 404 } else { 403 };
            assert_eq!(board.api(path, "", data).0, expected);
        }
        assert_eq!(
            ui.request(path, "", json!({"op":"read"}), &ui.access, false)
                .0,
            403
        );
        assert_eq!(ui.api(path, "", Value::Null).0, 400);
    }
}

#[test]
fn project_tasks_recheck_grants_and_enforce_version_actor_and_operation_key() {
    let lab = Lab::start();
    let ui = &lab.ui;
    let a = lab.team("alpha");
    let b = lab.team("beta");
    let list = ui.ok(TASKS, &a, Value::Null);
    assert_eq!(list["tasks"], json!([]));
    assert_eq!(list["actor"], "operator");
    assert_eq!(list["project_id"], a);
    assert_eq!(ui.api("/api/tasks?actor=operator", &a, Value::Null).0, 400);
    let create = json!({"op":"create","key":"task-one","to":"@dev","title":"Synthetic task","criteria":"Visible proof"});
    for name in ["actor", "as", "owner", "role", "address", "project_id"] {
        let mut extra = create.clone();
        extra[name] = json!("dev");
        assert_eq!(ui.api(TASKS, &a, extra).0, 400);
    }
    let created = ui.ok(TASKS, &a, create.clone());
    assert_eq!(created["task"]["owner"], "dev");
    assert_eq!(created["notifications"][0]["status"], "pending");
    let id = created["task"]["id"].as_str().unwrap();
    let version = created["task"]["version"].clone();
    let show = format!("{TASKS}?id={id}");
    assert_eq!(ui.ok(TASKS, &a, create.clone())["duplicate"], true);
    let mut changed = create;
    changed["title"] = json!("different");
    assert_eq!(ui.api(TASKS, &a, changed).0, 409);
    assert_eq!(
        ui.ok(TASKS, &a, Value::Null)["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(ui.api(&show, &b, Value::Null).0 >= 400);
    assert_eq!(ui.ok(TASKS, &b, Value::Null)["tasks"], json!([]));
    for op in [
        "accept", "withdraw", "decline", "start", "submit", "delegate", "handoff", "plan",
    ] {
        let forbidden = json!({"op":op,"id":id,"version":version,"key":"other"});
        assert_eq!(ui.api(TASKS, &a, forbidden).0, 400);
    }
    let takeover = json!({"op":"takeover","key":"change","to":"@lead","reason":"Transfer","id":id,"version":version});
    let result = ui.ok(TASKS, &a, takeover);
    assert_eq!(result["task"]["owner"], "lead");
    let cancel =
        json!({"op":"cancel","key":"cancel","reason":"Finished","id":id,"version":version});
    assert_eq!(ui.api(TASKS, &a, cancel.clone()).0, 409);
    let mut current = cancel;
    current["version"] = result["task"]["version"].clone();
    assert_eq!(ui.ok(TASKS, &a, current)["task"]["state"], "cancelled");
    let detail = ui.ok(&show, &a, Value::Null);
    assert!(!detail["events"].as_array().unwrap().is_empty());
    for response in [&list, &created, &detail] {
        let raw = response.to_string();
        for private in [
            "codex:",
            "address",
            "binding_token",
            "notice_ids",
            "instructions",
            "grant_id",
        ] {
            assert!(
                !raw.contains(private),
                "unexpected transport or binding data"
            );
        }
    }
    ui.ok("/api/project", "", json!({"op":"detach","id":a}));
    assert!(ui.api(&show, &a, Value::Null).0 >= 400);
}

#[test]
fn collaboration_web_is_project_scoped_and_uses_real_selection_and_explicit_receipts() {
    const CARDS: &str = "/api/capabilities";
    const ROOMS: &str = "/api/discuss";
    let lab = Lab::start();
    let ui = &lab.ui;
    let a = lab.team("sample-main");
    let b = lab.team("sample-other");
    let cards = ui.ok(CARDS, &a, Value::Null);
    let dev = cards["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "dev")
        .unwrap();
    assert_eq!(cards["actor"], "operator");
    assert_eq!(dev["editable"], true);
    let set = json!({"op":"set","key":"skills","to":"@dev","version":dev["version"],
        "skills":["layout","keyboard"],"available":true,"capacity":1,"summary":"sample"});
    let mut fake = set.clone();
    fake["actor"] = json!("lead");
    assert_eq!(ui.api(CARDS, &a, fake).0, 400);
    ui.ok(CARDS, &a, set.clone());
    assert_eq!(ui.ok(CARDS, &a, set)["duplicate"], true);
    let snapshot = ui.ok("/api/state", &a, Value::Null);
    let validated = ui.ok(
        "/api/action",
        &a,
        json!({"action":"validate","text":snapshot["config"]}),
    );
    for spec in [&snapshot["team"], &validated["spec"]] {
        let dev = spec["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["role"] == "dev")
            .unwrap();
        assert_eq!(
            dev["declaration"],
            json!({"skills":["File Skill"],"capacity":6})
        );
    }
    let pick = json!({"op":"pick","skills":["keyboard","layout"],"count":1});
    assert_eq!(ui.ok(CARDS, &a, pick.clone())["selected"], json!(["dev"]));
    assert_eq!(ui.ok(CARDS, &b, pick.clone())["selected"], json!([]));
    let create = json!({"op":"create","key":"room","skills":["layout"],"count":1,"title":"sample"});
    let started = ui.ok(ROOMS, &a, create.clone());
    let room = &started["group"];
    assert!(room["members"].as_array().unwrap().contains(&json!("dev")));
    assert_eq!(ui.ok(ROOMS, &a, create)["duplicate"], true);
    let id = &room["id"];
    let view = format!("{ROOMS}?id={}", id.as_str().unwrap());
    assert!(ui.api(&view, &b, Value::Null).0 >= 400);
    assert_eq!(ui.ok(ROOMS, &b, Value::Null)["groups"], json!([]));
    let post =
        json!({"op":"post","key":"say","version":room["version"],"id":id,"text":"sample message"});
    let said = ui.ok(ROOMS, &a, post.clone());
    assert_eq!(said["notifications"], json!([]));
    assert_eq!(ui.ok(ROOMS, &a, post)["duplicate"], true);
    let asked=ui.ok(ROOMS,&a,json!({"op":"request","key":"ask","version":said["group"]["version"],"id":id,"targets":["@dev"],"text":"comment"}));
    let v = &asked["group"]["version"];
    assert_eq!(asked["group"]["asked"], json!(["dev"]));
    assert!(ui.api(ROOMS,&a,json!({"op":"request","key":"again","version":v,"id":id,"targets":["@dev"],"text":"again"})).0>=400);
    let page = ui.ok(ROOMS, &a, json!({"op":"read","id":id,"after":0,"limit":1}));
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["next_after"], 1);
    assert_eq!(page["has_more"], true);
    assert_eq!(ui.ok(&view, &a, Value::Null)["group"]["read_through"], 0);
    let receipt = ui.ok(
        ROOMS,
        &a,
        json!({"op":"ack","key":"ack","id":id,"through":2,"version":v}),
    );
    assert_eq!(receipt["group"]["read_through"], 2);
    let archived=ui.ok(ROOMS,&a,json!({"op":"archive","key":"end","version":v,"id":id,"conclusion":"complete","disagreements":"none","next_steps":"monitor"}));
    assert_eq!(archived["group"]["state"], "archived");
    let task = json!({"op":"create","title":"sample task","criteria":"sample proof","to":"auto","skills":["layout"],"key":"auto"});
    let assigned = ui.ok(TASKS, &a, task.clone());
    assert_eq!(assigned["task"]["owner"], "dev");
    assert_eq!(assigned["task"]["selection"]["skills"], json!(["layout"]));
    assert_eq!(ui.ok(CARDS, &a, pick)["selected"], json!([]));
    assert_eq!(ui.ok(TASKS, &a, task)["duplicate"], true);
    for v in [cards, started, said, asked, archived, assigned] {
        assert_eq!(v["project_id"], a);
        let raw = v.to_string();
        for private in [
            "codex:",
            "address",
            "binding_token",
            "notice_ids",
            "instructions",
            "grant_id",
        ] {
            assert!(!raw.contains(private), "unexpected internal field")
        }
    }
}
