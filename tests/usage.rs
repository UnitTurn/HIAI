//! Real desktop usage command and daemon against disposable synthetic sources.
//! No user sessions, model, actual API keys or data from the host are used.
use chrono::{DateTime, Utc};
use notify::Watcher;
use rusqlite::{Connection, params};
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

fn at() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}
fn stamp(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339()
}
fn append(file: &Path, item: &Value) {
    let mut f = OpenOptions::new().append(true).open(file).unwrap();
    writeln!(f, "{item}").unwrap();
}

struct Lab {
    _temp: tempfile::TempDir,
    home: PathBuf,
    root: PathBuf,
    codex: PathBuf,
    agy: PathBuf,
    c: String,
    a: String,
}
impl Lab {
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
        c.env_clear().current_dir(&self.root);
        for name in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(v) = std::env::var_os(name) {
                c.env(name, v);
            }
        }
        for name in [
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            c.env(name, &self.home);
        }
        c.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("missing/codex.exe"),
        );
        c
    }
    fn call(&self, args: &[&str]) -> Value {
        let out = self.cmd().args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn hook(&self, host: &str, id: &str) {
        let msg = json!({"hook_event_name":if host=="codex"{"UserPromptSubmit"}else{"SessionStart"},"turn_id":"fixture","session_id":id,"cwd":self.root});
        let mut child = self
            .cmd()
            .arg("--project")
            .arg(&self.root)
            .args(["hook", host])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(msg.to_string().as_bytes())
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    }
    fn new() -> Self {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = tmp.path().join("home");
        let root = tmp.path().join("meter 计量");
        let c = Uuid::new_v4().to_string();
        let a = Uuid::new_v4().to_string();
        let codex = home.join(format!("codex/sessions/rollout-{c}.jsonl"));
        let agy = home.join(format!(
            ".gemini/antigravity/brain/{a}/.system_generated/logs/transcript.jsonl"
        ));
        fs::create_dir(&root).unwrap();
        for file in [&codex, &agy] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, []).unwrap();
        }
        let idx = Connection::open(home.join("codex/state_5.sqlite")).unwrap();
        idx.execute_batch("CREATE TABLE threads(
            id TEXT PRIMARY KEY,cwd TEXT,rollout_path TEXT,source TEXT DEFAULT 'vscode',
            thread_source TEXT DEFAULT 'user',history_mode TEXT DEFAULT 'paginated',
            agent_path TEXT, attached_thread_parent_id TEXT,archived INTEGER DEFAULT 0,archived_at INTEGER);
            CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);").unwrap();
        idx.execute(
            "INSERT INTO threads(id,cwd,rollout_path) VALUES (?,?,?)",
            params![c, root.to_str(), codex.to_str()],
        )
        .unwrap();
        drop(idx);
        let lab = Self {
            _temp: tmp,
            root,
            home,
            codex,
            agy,
            c,
            a,
        };
        lab.call(&["install", "--global"]);
        lab.call(&["init"]);
        fs::write(lab.root.join("team.toml"),
            "version=1\n[team]\nname='meter'\n[[members]]\nrole='lead'\nharness='codex'\nmode='existing'\ninstructions='private'\n[[members]]\nrole='review'\nharness='agy'\nmode='existing'\ninstructions='private'\n").unwrap();
        for (name, host, id) in [("lead", "codex", &lab.c), ("review", "agy", &lab.a)] {
            lab.hook(host, id);
            lab.call(&["team", "bind", name, &format!("{host}:{id}")]);
        }
        assert_eq!(lab.call(&["team", "up"])["state"], "ready");
        lab
    }
    fn codex_row(&self, key: &str) -> Value {
        json!({"timestamp":stamp(at()),"type":"token_usage_record",
            "payload":{"thread_id":self.c,"response_id":key,"turn_id":self.c,"model":"gpt-6.3-astra",
             "usage":{"input_tokens":100,"cached_input_tokens":70,"output_tokens":10,"reasoning_output_tokens":5,"total_tokens":110},
             "thread_token_usage":{"input_tokens":9000000},"content":"never-store-this"}})
    }
    fn agy_row(&self, seq: u64) -> Value {
        json!({"step_index":seq,"created_at":stamp(at()),"model":"example-hydrogen",
         "source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","input_tokens":4,"cache_read_tokens":200,
         "output_tokens":6,"thinking":"never-store-this","content":"never-store-this"})
    }
    fn counters(&self) -> (i64, i64) {
        let db = Connection::open(self.root.join(".hiai/mail.sqlite3")).unwrap();
        db.query_row(
            "SELECT (SELECT count(*) FROM messages),(SELECT sum(touched) FROM peers)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        if self.home.join(".hiai-user/daemon").is_dir() {
            let _ = self.cmd().args(["daemon", "stop"]).output();
        }
    }
}

#[test]
fn measured_usage_is_deduplicated_scoped_and_redacted() {
    let lab = Lab::new();
    let mail = lab.counters();
    let mut historical = lab.codex_row("resp_history");
    historical["timestamp"] = json!(stamp(at() - 86_400_000));
    append(&lab.codex, &historical);
    let first = lab.codex_row("resp_private_identifier");
    append(&lab.codex, &first);
    append(&lab.codex, &first);
    let agy = lab.agy_row(12);
    append(&lab.agy, &agy);
    append(&lab.agy, &agy);
    let report = lab.call(&["usage", "--hours", "24"]);
    assert_eq!(report["totals"]["calls"], 2, "{report}");
    assert_eq!(report["totals"]["total_tokens"], 320);
    assert_eq!(report["totals"]["input_tokens"], 34);
    assert_eq!(report["totals"]["priced_calls"], 1);
    for private in [
        &lab.a[..],
        &lab.c,
        "resp_private_identifier",
        "never-store-this",
        "transcript.jsonl",
        "private",
    ] {
        assert!(!report.to_string().contains(private));
    }
    for entry in fs::read_dir(lab.home.join(".hiai-user/desktop-usage")).unwrap() {
        let data = fs::read(entry.unwrap().path()).unwrap();
        for needle in [
            &lab.a[..],
            &lab.c,
            "resp_private_identifier",
            "never-store-this",
        ] {
            assert!(memchr::memmem::find(&data, needle.as_bytes()).is_none());
        }
    }
    let price = lab.home.join(".hiai-user/usage-rates.toml");
    fs::write(&price,"[[rates]]\nhost='agy'\nmodel='example-hydrogen'\nunit='CNY'\ninput=2.0\ncached=0.1\noutput=5.0\n").unwrap();
    let priced = lab.call(&["usage"]);
    assert_eq!(priced["totals"]["costs"].as_array().unwrap().len(), 2);
    assert_eq!(priced["totals"]["priced_calls"], 2);
    assert_eq!(priced["totals"]["calls"], 2);
    fs::write(&price, "[[rates]]\noutput = nan\n").unwrap();
    let invalid = lab.call(&["usage"]);
    assert_eq!(invalid["pricing_error"], true);
    assert_eq!(invalid["totals"]["priced_calls"], 0);
    assert_eq!(invalid["totals"]["total_tokens"], 320);
    // A truncated source can replay the same response under a fresh log.
    // Never recount it, and do not trust two different counters for one ID.
    fs::write(&lab.codex, b"").unwrap();
    append(&lab.codex, &first);
    assert_eq!(lab.call(&["usage"])["totals"]["calls"], 2);
    let mut conflicting = first.clone();
    conflicting["payload"]["usage"]["cached_input_tokens"] = json!(35);
    append(&lab.codex, &conflicting);
    let conflict = lab.call(&["usage"]);
    assert_eq!(conflict["totals"]["calls"], 1);
    assert_eq!(conflict["roles"][0]["status"], "partial");
    assert_eq!(conflict["totals"]["partial"], true);
    // A different digest should still be accepted after a bad event.
    append(&lab.codex, &lab.codex_row("resp_next"));
    assert_eq!(lab.call(&["usage"])["totals"]["calls"], 2);
    assert_eq!(mail, lab.counters());
    let idx = Connection::open(lab.home.join("codex/state_5.sqlite")).unwrap();
    idx.execute("UPDATE threads SET archived=1", []).unwrap();
    drop(idx);
    let missing = lab.call(&["usage"]);
    assert_eq!(missing["totals"]["calls"], 1);
    assert_eq!(missing["totals"]["partial"], true);
    assert!(missing["roles"][0]["calls"].is_null());
    lab.call(&["detach"]);
    assert!(!lab.cmd().arg("usage").output().unwrap().status.success());
}

#[test]
fn daemon_captures_appends_without_open_ui_or_foreground_read() {
    let lab = Lab::new();
    let mail = lab.counters();
    let (tx, rx) = mpsc::sync_channel(1);
    let mut watcher = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
        if e.is_ok_and(|e| e.paths.iter().any(|p| p.ends_with("usage.pulse"))) {
            let _ = tx.try_send(());
        }
    })
    .unwrap();
    watcher
        .watch(&lab.root.join(".hiai"), notify::RecursiveMode::NonRecursive)
        .unwrap();
    let wait = |n: i64| {
        let until = Instant::now() + Duration::from_secs(18);
        loop {
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("missing daemon usage event");
            let mut calls = 0i64;
            for entry in fs::read_dir(lab.home.join(".hiai-user/desktop-usage")).unwrap() {
                let p = entry.unwrap().path();
                if p.extension().is_some_and(|e| e == "sqlite3") {
                    let db =
                        Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                            .unwrap();
                    calls += db
                        .query_row("SELECT count(*) FROM usage_events", [], |r| {
                            r.get::<_, i64>(0)
                        })
                        .unwrap()
                }
            }
            if calls == n {
                break;
            }
        }
    };
    append(&lab.codex, &lab.codex_row("resp_a"));
    assert_eq!(lab.call(&["daemon", "start"])["running"], true);
    wait(1);
    append(&lab.agy, &lab.agy_row(91));
    wait(2);
    lab.call(&["daemon", "restart"]);
    append(&lab.codex, &lab.codex_row("resp_b"));
    wait(3);
    let next = lab.codex_row("resp_c").to_string();
    let mut f = OpenOptions::new().append(true).open(&lab.codex).unwrap();
    f.write_all(&next.as_bytes()[..18]).unwrap();
    f.flush().unwrap();
    assert_eq!(lab.call(&["usage"])["totals"]["calls"], 3);
    f.write_all(&next.as_bytes()[18..]).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    wait(4);
    assert_eq!(lab.call(&["usage"])["totals"]["calls"], 4);
    assert_eq!(mail, lab.counters());
}
