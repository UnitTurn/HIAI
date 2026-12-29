//! Multi-root desktop metering in an isolated synthetic profile. The fake
//! desktop consists only of two SQLite indices and counter-only JSON lines.
use chrono::{DateTime, Utc};
use notify::Watcher;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const ASSIGN: &str = "thread-project-assignments";
const HOST: &str = "thread-project-membership-host-ids";
const PROJECTS: &str = "local-projects";
const UNASSIGNED: &str = "projectless-thread-ids";
const PROJECT: &str = "synthetic-project";

struct Lab {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    thread: String,
    file: PathBuf,
}

impl Lab {
    fn cmd(&self, root: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear().current_dir(root).stdin(Stdio::null());
        for key in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in [
            "USERPROFILE",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "TMPDIR",
            "PATH",
        ] {
            cmd.env(key, &self.home);
        }
        cmd.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("absent/codex.exe"),
        );
        cmd
    }
    fn call_at(&self, root: &Path, args: &[&str]) -> Value {
        let out = self.cmd(root).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn call(&self, args: &[&str]) -> Value {
        self.call_at(&self.root, args)
    }
    fn hook(&self, root: &Path) {
        let payload = json!({"hook_event_name":"UserPromptSubmit","session_id":self.thread,
            "turn_id":Uuid::new_v4(),"cwd":root});
        let mut child = self
            .cmd(root)
            .args(["hook", "codex"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }
    fn state(&self) -> Connection {
        Connection::open(self.home.join("codex/state_5.sqlite")).unwrap()
    }
    fn index_path(&self) -> PathBuf {
        self.home.join("codex/.codex-global-state.sqlite")
    }
    fn settings(&self) -> Connection {
        Connection::open(self.index_path()).unwrap()
    }
    fn setting(&self, name: &str, value: Value) {
        self.settings()
            .execute(
                "INSERT OR REPLACE INTO settings VALUES('global',?,?)",
                params![name, value.to_string()],
            )
            .unwrap();
    }
    fn mapping(&self) -> Value {
        json!({(&self.thread):{"projectKind":"local","projectId":PROJECT}})
    }
    fn roots(&self) -> Value {
        json!([
            self.root.parent().unwrap(),
            self.root.parent().unwrap().join("extra"),
            self.root
        ])
    }
    fn workspace(&self, roots: Value) {
        self.setting(
            PROJECTS,
            json!({(PROJECT):{"id":PROJECT,"rootPaths":roots}}),
        );
    }
    fn bind(&self) {
        self.hook(&self.root);
        self.call(&["team", "bind", "lead", &format!("codex:{}", self.thread)]);
        self.call(&["team", "up"]);
    }
    fn new() -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = dir.path().join("home");
        let root = dir.path().join("workspace/synthetic");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(root.parent().unwrap().join("extra")).unwrap();
        let thread = Uuid::new_v4().to_string();
        let file = home.join(format!("codex/sessions/rollout-{thread}.jsonl"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"{}\n").unwrap();
        let lab = Self {
            _temp: dir,
            home,
            root,
            thread,
            file,
        };
        lab.state().execute_batch("CREATE TABLE threads(
            id TEXT PRIMARY KEY,cwd TEXT,rollout_path TEXT,source TEXT DEFAULT 'vscode',
            thread_source TEXT DEFAULT 'user',history_mode TEXT DEFAULT 'paginated',
            agent_path TEXT, attached_thread_parent_id TEXT,archived INTEGER DEFAULT 0,archived_at INTEGER);
            CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);").unwrap();
        lab.state()
            .execute(
                "INSERT INTO threads(id,cwd,rollout_path) VALUES (?,?,?)",
                params![
                    lab.thread,
                    lab.root.parent().unwrap().to_str(),
                    lab.file.to_str()
                ],
            )
            .unwrap();
        lab.settings()
            .execute_batch(
                "CREATE TABLE settings(scope TEXT,key TEXT,value TEXT,PRIMARY KEY(scope,key))",
            )
            .unwrap();
        lab.setting(ASSIGN, lab.mapping());
        lab.setting(HOST, json!({(&lab.thread):"local"}));
        lab.setting(UNASSIGNED, json!([]));
        lab.workspace(lab.roots());
        lab.call(&["install", "--global"]);
        lab.call(&["init"]);
        fs::write(lab.root.join("team.toml"), "version=1\n[team]\nname='fixture'\n[[members]]\nrole='lead'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n").unwrap();
        lab.bind();
        lab
    }
    fn append(&self, key: &str) {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let t = DateTime::<Utc>::from_timestamp_millis(ms)
            .unwrap()
            .to_rfc3339();
        let row = json!({"timestamp":t,"type":"token_usage_record","payload":{
            "thread_id":self.thread, "response_id":key,"model":"gpt-6.3-astra",
            "usage":{"input_tokens":12,"cached_input_tokens":4,"output_tokens":6,"total_tokens":18}}});
        writeln!(
            OpenOptions::new().append(true).open(&self.file).unwrap(),
            "{row}"
        )
        .unwrap();
    }
    fn role(&self) -> Value {
        let report = self.call(&["usage"]);
        assert!(!report.to_string().contains(&self.thread));
        assert!(!report.to_string().contains(PROJECT));
        report["roles"][0].clone()
    }
    fn hidden(&self) {
        let r = self.role();
        assert!(r["calls"].is_null() && r["status"] == "unavailable", "{r}");
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if self.home.join(".hiai-user/daemon").is_dir() {
            let _ = self.cmd(&self.root).args(["daemon", "stop"]).output();
        }
    }
}

#[test]
fn verified_multi_root_is_counted_once_without_promoting_presence_or_old_bindings() {
    let lab = Lab::new();
    lab.append("response_a");
    lab.append("response_a");
    let report = lab.call(&["usage"]);
    let role = &report["roles"][0];
    assert_eq!(role["coverage"], "bound_session", "{role}");
    assert_eq!(role["calls"], 1);
    assert_eq!(role["total_tokens"], 18);
    assert_eq!(
        report["workload"]["window"]["roles"][0]["coverage"],
        "bound_session"
    );
    assert_eq!(lab.role()["calls"], 1);
    let mailbox = Connection::open(lab.root.join(".hiai/mail.sqlite3")).unwrap();
    mailbox
        .execute("UPDATE peers SET lifecycle='idle' WHERE host='codex'", [])
        .unwrap();
    let before = lab.call(&["peers"]);
    let address = format!("codex:{}", lab.thread);
    let native = before["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["address"] == address)
        .unwrap();
    assert_eq!(native["lifecycle"], "ended");
    assert_eq!(lab.role()["calls"], 1);
    assert_eq!(lab.call(&["peers"]), before);
    mailbox
        .execute("UPDATE peers SET source='cli' WHERE host='codex'", [])
        .unwrap();
    lab.hidden();
    lab.hook(&lab.root);
    lab.call(&["team", "unbind", "lead"]);
    lab.bind();
    lab.append("response_b");
    assert_eq!(lab.role()["calls"], 1);
    lab.call(&["detach"]);
    assert!(
        !lab.cmd(&lab.root)
            .arg("usage")
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn revoked_or_conflicting_membership_cannot_publish_even_an_unchanged_ledger() {
    let lab = Lab::new();
    lab.append("response_a");
    assert_eq!(lab.role()["calls"], 1);
    lab.setting(ASSIGN, json!({}));
    assert_eq!(lab.role()["coverage"], "membership_unverified");
    lab.setting(ASSIGN, lab.mapping());
    lab.setting(HOST, json!({(&lab.thread):"remote"}));
    lab.hidden();
    lab.setting(HOST, json!({(&lab.thread):"local"}));
    lab.setting(UNASSIGNED, json!([lab.thread]));
    lab.hidden();
    lab.setting(UNASSIGNED, json!([]));
    for roots in [
        json!([lab.root]),
        json!([lab.root.parent()]),
        json!([lab.root, lab.root.parent(), lab.root]),
    ] {
        lab.workspace(roots);
        lab.hidden();
    }
    lab.workspace(lab.roots());
    assert_eq!(lab.role()["calls"], 1);
    let other = lab.root.parent().unwrap().join("extra");
    lab.call_at(&other, &["init"]);
    lab.hook(&other);
    assert_eq!(lab.role()["coverage"], "binding_conflict");
    lab.call_at(&other, &["detach"]);
    assert_eq!(lab.role()["calls"], 1);
}

#[test]
fn ineligible_index_or_replaced_rollout_never_reuses_old_proof() {
    let lab = Lab::new();
    lab.append("response_a");
    assert_eq!(lab.role()["calls"], 1);
    let db = lab.state();
    for (bad, restore) in [
        ("source='cli'", "source='vscode'"),
        ("archived_at=1", "archived_at=NULL"),
        ("agent_path='child'", "agent_path=NULL"),
        (
            "thread_source='hiai.desktop'",
            "thread_source='agent_created_thread'",
        ),
    ] {
        db.execute(&format!("UPDATE threads SET {bad}"), [])
            .unwrap();
        lab.hidden();
        db.execute(&format!("UPDATE threads SET {restore}"), [])
            .unwrap();
    }
    db.execute("INSERT INTO thread_spawn_edges VALUES(?)", [&lab.thread])
        .unwrap();
    lab.hidden();
    db.execute("DELETE FROM thread_spawn_edges", []).unwrap();
    assert_eq!(lab.role()["calls"], 1);
    let other = lab.file.with_file_name("second-link");
    fs::hard_link(&lab.file, &other).unwrap();
    lab.hidden();
    fs::remove_file(&other).unwrap();
    let archive = lab.file.with_file_name("old");
    fs::rename(&lab.file, archive).unwrap();
    fs::write(&lab.file, b"{}\n").unwrap();
    assert!(lab.role()["calls"].is_null());
    lab.append("response_b");
    assert_eq!(lab.role()["calls"], 1);
    fs::hard_link(lab.index_path(), lab.home.join("second-index")).unwrap();
    lab.hidden();
}

#[test]
fn daemon_discovers_a_late_assignment_and_replays_after_restart() {
    let lab = Lab::new();
    lab.setting(ASSIGN, json!({}));
    lab.append("response_a");
    let (tx, rx) = mpsc::channel();
    let mut watch = notify::recommended_watcher(move |evt: notify::Result<notify::Event>| {
        if evt.is_ok_and(|e| e.paths.iter().any(|p| p.ends_with("usage.pulse"))) {
            let _ = tx.send(());
        }
    })
    .unwrap();
    watch
        .watch(&lab.root.join(".hiai"), notify::RecursiveMode::NonRecursive)
        .unwrap();
    let until = |expected: i64| {
        let end = Instant::now() + Duration::from_secs(18);
        loop {
            rx.recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("usage event");
            let mut count = 0;
            for file in fs::read_dir(lab.home.join(".hiai-user/desktop-usage")).unwrap() {
                let path = file.unwrap().path();
                if path.extension().is_some_and(|s| s == "sqlite3") {
                    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .unwrap();
                    count += db
                        .query_row("SELECT count(*) FROM usage_events", [], |row| {
                            row.get::<_, i64>(0)
                        })
                        .unwrap();
                }
            }
            if count == expected {
                break;
            }
        }
    };
    assert_eq!(lab.call(&["daemon", "start"])["running"], true);
    std::thread::sleep(Duration::from_millis(1800));
    assert!(!lab.home.join(".hiai-user/desktop-usage").exists());
    lab.setting(ASSIGN, lab.mapping());
    until(1);
    lab.call(&["daemon", "restart"]);
    lab.append("response_a");
    lab.append("response_b");
    until(2);
    assert_eq!(lab.role()["calls"], 2);
}
