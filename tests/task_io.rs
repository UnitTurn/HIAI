//! Disposable desktop identities, dummy mailbox and isolated daemon profile.
//! The host executable path is deliberately missing. Never discover a client.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs::{self, File},
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Lab {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    left: String,
    right: String,
    running: Cell<bool>,
}

impl Lab {
    fn new() -> Self {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = tmp.path().join("project");
        let home = tmp.path().join("home");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(home.join("codex")).unwrap();
        let lab = Self {
            _tmp: tmp,
            root,
            home,
            left: Uuid::new_v4().to_string(),
            right: Uuid::new_v4().to_string(),
            running: Cell::new(false),
        };
        lab.call(None, &["install", "--global"]);
        lab.call(None, &["init"]);
        fs::write(lab.root.join("team.toml"),"version=1\n[team]\nname='fixture'\n[[members]]\nrole='left'\nharness='codex'\nmode='existing'\ninstructions='test'\n[[members]]\nrole='right'\nharness='codex'\nmode='existing'\ninstructions='test'\n").unwrap();
        for (name, peer) in [("left", &lab.left), ("right", &lab.right)] {
            lab.hook(peer, "SessionStart");
            lab.call(None, &["team", "bind", name, &format!("codex:{peer}")]);
        }
        lab.call(None, &["team", "up"]);
        lab
    }

    fn db(&self) -> Connection {
        Connection::open(self.root.join(".hiai/mail.sqlite3")).unwrap()
    }

    fn cmd(&self, actor: Option<&str>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear().current_dir(&self.root).stdin(Stdio::null());
        for name in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for name in [
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            cmd.env(name, &self.home);
        }
        cmd.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("missing/codex.exe"),
        );
        if let Some(id) = actor {
            cmd.env("CODEX_THREAD_ID", id);
        }
        cmd
    }

    fn parse(out: Output) -> Value {
        assert!(
            out.status.success(),
            "fixture command failed: {} / {} / {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn call(&self, actor: Option<&str>, args: &[&str]) -> Value {
        Self::parse(self.cmd(actor).args(args).output().unwrap())
    }

    fn input(&self, actor: Option<&str>, args: &[&str], value: Value) -> Value {
        let mut child = self
            .cmd(actor)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
        Self::parse(child.wait_with_output().unwrap())
    }

    fn hook(&self, id: &str, event: &str) -> Value {
        self.input(
            None,
            &["hook", "codex"],
            json!({"hook_event_name":event,"session_id":id,"cwd":self.root}),
        )
    }

    fn create(&self, key: &str) -> Value {
        self.call(
            None,
            &[
                "task",
                "create",
                "@left",
                "sensitive fixture",
                "--criteria",
                "not a command",
                "--key",
                key,
            ],
        )
    }

    // Simulate only the worker lease and status. No older program is run.
    fn worker(&self, version: &str) -> File {
        let dir = self.home.join(".hiai-user/daemon");
        fs::create_dir_all(&dir).unwrap();
        let worker = File::create(dir.join("worker.lock")).unwrap();
        worker.try_lock().unwrap();
        let generation = Uuid::new_v4();
        fs::write(
            dir.join("intent.json"),
            json!({"generation":generation,"wanted":true}).to_string(),
        )
        .unwrap();
        fs::write(
            dir.join("report.json"),
            json!({"generation":generation,"version":version,
            "worker":42,"supervisor":43,"since_ms":1,"restarts":0,"failed":false})
            .to_string(),
        )
        .unwrap();
        worker
    }

    fn notice(&self, id: &str, version: i64) -> String {
        self.db()
            .query_row(
                "SELECT message_id FROM hiai_task_notices WHERE task_id=? AND version=?",
                params![id, version],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn count(&self) -> i64 {
        self.db()
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if self.running.get() {
            let _ = self.cmd(None).args(["daemon", "stop"]).output();
        }
    }
}

#[test]
fn concurrent_identical_writers_materialize_one_notification() {
    let lab = Lab::new();
    lab.hook(&lab.left, "UserPromptSubmit");
    let launch = || {
        lab.cmd(None)
            .args([
                "task",
                "create",
                "@left",
                "concurrent",
                "--criteria",
                "ok",
                "--key",
                "shared",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = launch();
    let second = launch();
    let a = Lab::parse(first.wait_with_output().unwrap());
    let b = Lab::parse(second.wait_with_output().unwrap());
    assert_ne!(a["duplicate"], b["duplicate"]);
    assert_eq!(a["task"]["id"], b["task"]["id"]);
    assert_eq!(lab.count(), 1);
    assert_eq!(
        lab.db()
            .query_row("SELECT count(*) FROM hiai_task_notices", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn old_and_absent_daemons_deliver_once_without_forwarding_task_text() {
    let lab = Lab::new();
    lab.hook(&lab.left, "UserPromptSubmit");
    for (index, version) in [None, Some("0.8.5")].into_iter().enumerate() {
        let _lease = version.map(|s| lab.worker(s));
        let key = format!("stable-{index}");
        let view = lab.create(&key);
        assert!(view.get("notice_ids").is_none());
        let task = view["task"]["id"].as_str().unwrap();
        assert_eq!(view["notifications"][0]["status"], "hook_pending", "{view}");
        assert_eq!(view["notifications"][0]["role"], "left");
        let msg = lab.notice(task, 1);
        // Only the authorized recipient gets a scoped, structured preview.
        // A legacy mailbox read stays an ID-only pointer, as does storage.
        let hook = lab.hook(&lab.left, "PostToolUse");
        let body = hook["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        let packet: Vec<Value> = serde_json::from_str(body.lines().last().unwrap()).unwrap();
        assert_eq!(packet.len(), 1);
        assert_eq!(packet[0]["id"], msg);
        assert_eq!(packet[0]["mode"], "prefetch");
        assert_eq!(packet[0]["notice"]["id"], task);
        assert_eq!(packet[0]["notice"]["data"]["title"], "sensitive fixture");
        assert_eq!(packet[0]["notice"]["data"]["criteria"], "not a command");
        assert!(packet[0].get("reply_command").is_none());
        assert!(
            !packet[0]["notice"]["open"]
                .as_str()
                .unwrap()
                .contains("sensitive fixture")
        );
        let unrelated = lab.hook(&lab.right, "PostToolUse").to_string();
        assert!(!unrelated.contains(&msg) && !unrelated.contains("sensitive fixture"));
        let (stored, seen): (String, bool) = lab
            .db()
            .query_row(
                "SELECT body,read_at IS NOT NULL FROM messages WHERE id=?",
                [&msg],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(!stored.contains("sensitive fixture") && !seen);
        let read = lab.call(Some(&lab.left), &["read", &msg]);
        assert!(read.get("reply_command").is_none());
        assert_eq!(read["task_notice"]["id"], task);
        assert!(read["body"].as_str().unwrap().contains("task show"));
        assert!(!read.to_string().contains("sensitive fixture"));
        let replay = lab.create(&key);
        assert_eq!(replay["duplicate"], true);
        assert_eq!(replay["task"]["id"], task);
        assert_eq!(lab.count(), index as i64 + 1);
        assert!(
            !lab.hook(&lab.left, "PostToolUse")
                .to_string()
                .contains(&msg)
        );
    }
}

#[test]
fn a_committed_intent_recovers_after_interruption_but_a_reserved_push_is_never_repeated() {
    let lab = Lab::new();
    let lease = lab.worker(env!("CARGO_PKG_VERSION"));
    let original = lab.create("resume");
    assert_eq!(original["notifications"][0]["status"], "pending");
    let id = original["task"]["id"].as_str().unwrap();
    let notice = lab.notice(id, 1);
    assert_eq!(lab.count(), 0);
    drop(lease);
    lab.call(None, &["task", "list"]);
    lab.call(Some(&lab.left), &["task", "show", id]);
    assert_eq!(lab.count(), 0);
    let replay = lab.create("resume");
    assert_eq!(replay["duplicate"], true);
    assert_eq!(
        replay["notifications"][0]["status"], "retry_pending",
        "{replay}"
    );
    assert_eq!(lab.count(), 1);
    let db = lab.db();
    db.execute(
        "DELETE FROM hiai_push_recovery WHERE message_id=?",
        [&notice],
    )
    .unwrap();
    db.execute(
        "UPDATE hiai_task_notices SET phase='pending' WHERE message_id=?",
        [&notice],
    )
    .unwrap();
    db.execute(
        "UPDATE messages SET route='pushing',notice_at=1 WHERE id=?",
        [&notice],
    )
    .unwrap();
    let uncertain = lab.create("resume");
    assert_eq!(uncertain["notifications"][0]["status"], "delivery_unknown");
    assert_eq!(lab.count(), 1);
    assert_eq!(lab.notice(id, 1), notice);
    // The original transport status is still uncertain, even when the
    // destination explicitly reads the one message and commits a receipt.
    let denied = lab
        .cmd(Some(&lab.right))
        .args(["read", &notice])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(1));
    let read = lab.call(Some(&lab.left), &["read", &notice]);
    assert_eq!(read["acknowledged"], true);
    assert!(read["read_ms"].is_i64());
    assert_eq!(read["route"], "delivery_unknown");
    let status = lab.cmd(None).args(["status", &notice]).output().unwrap();
    assert_eq!(status.status.code(), Some(3));
    let saved: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(saved["route"], "delivery_unknown");
    assert_eq!(saved["read_ms"], read["read_ms"]);
    assert_eq!(lab.create("resume")["duplicate"], true);
    assert_eq!(lab.count(), 1);
}

#[test]
fn role_identity_and_version_are_required_before_delegation_or_control_transfer() {
    let lab = Lab::new();
    let task = lab.create("root");
    let id = task["task"]["id"].as_str().unwrap();
    let start = ["task", "start", id, "-v", "1", "-k", "starting"];
    let address = format!("codex:{}", lab.left);
    for actor in [None, Some(lab.right.as_str())] {
        assert!(
            !lab.cmd(actor)
                .args(["--as", &address])
                .args(start)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert!(
        !lab.cmd(Some(&lab.left))
            .env("CODEX_SESSION_ID", &lab.right)
            .args(start)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !lab.cmd(Some(&lab.left))
            .env("HIAI_MANAGED_SESSION", "1")
            .args(start)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !lab.cmd(Some(&lab.left))
            .env("ANTIGRAVITY_CONVERSATION_ID", &lab.right)
            .arg("--project")
            .arg(&lab.root)
            .args(["--as", &format!("agy:{}", lab.right)])
            .args(start)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        lab.call(Some(&lab.left), &start)["task"]["state"],
        "working"
    );
    let plan = lab.input(
        Some(&lab.left),
        &["task", "plan", id, "-v", "2", "-k", "plan", "-"],
        json!([
            {"ref":"last","to":"@right","title":"later","criteria":"done","needs":["first"]},
            {"ref":"first","to":"@right","title":"now","criteria":"done"}
        ]),
    );
    assert_eq!(plan["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(plan["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(plan["notifications"][0]["role"], "right");
    assert_eq!(plan["notifications"][0]["status"], "retry_pending");
}

#[test]
fn stale_handoff_notifications_do_not_get_retried_after_daemon_restart() {
    let lab = Lab::new();
    let mut obsolete = Vec::new();
    for action in ["withdraw", "accept", "expire"] {
        let view = lab.create(action);
        let id = view["task"]["id"].as_str().unwrap();
        let invitation = lab.call(
            Some(&lab.left),
            &[
                "task",
                "handoff",
                id,
                "@right",
                "-k",
                &format!("ask-{action}"),
                "-v",
                "1",
                "--reason",
                "handoff fixture",
            ],
        );
        assert_eq!(invitation["task"]["owner"], "left");
        assert_eq!(invitation["task"]["handoff"]["to"], "right");
        assert_eq!(invitation["notifications"][0]["status"], "retry_pending");
        let msg = lab.notice(id, 2);
        obsolete.push(msg);
        if action == "expire" {
            lab.db()
                .execute(
                    "UPDATE hiai_tasks SET data=json_set(data,'$.offer.expires_ms',1) WHERE id=?",
                    [id],
                )
                .unwrap();
        } else {
            let actor = if action == "accept" {
                &lab.right
            } else {
                &lab.left
            };
            let updated = lab.call(
                Some(actor),
                &[
                    "task",
                    action,
                    id,
                    "-v",
                    "2",
                    "-k",
                    &format!("end-{action}"),
                ],
            );
            assert_eq!(
                updated["task"]["owner"],
                if action == "accept" { "right" } else { "left" }
            );
        }
    }
    let db = lab.db();
    db.execute("UPDATE hiai_push_recovery SET due=1", [])
        .unwrap();
    lab.running.set(true);
    assert_eq!(lab.call(None, &["daemon", "start"])["running"], true);
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let pending: i64 = db
            .query_row(
                "SELECT count(*) FROM hiai_push_recovery
            WHERE message_id IN (SELECT value FROM json_each(?))",
                [json!(obsolete).to_string()],
                |r| r.get(0),
            )
            .unwrap();
        if pending == 0 {
            break;
        }
        assert!(Instant::now() < until, "expired handoffs still registered");
        std::thread::sleep(Duration::from_millis(100));
    }
    lab.call(None, &["daemon", "stop"]);
    lab.running.set(false);
    for msg in obsolete {
        let read = lab.call(Some(&lab.right), &["read", &msg]);
        assert_eq!(read["task_notice"]["status"], "stale");
        assert!(!read.to_string().contains("handoff fixture"));
    }
}

#[test]
fn managed_decisions_remain_pending_without_a_capable_worker() {
    // Construct a previously published managed seat in the synthetic DB.
    // No team start, managed execution, shell or provider is invoked here.
    let lab = Lab::new();
    let db = lab.db();
    let config = lab.root.join("team.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(
            "role='right'\nharness='codex'\nmode='existing'",
            "role='right'\nharness='codex'",
        ),
    )
    .unwrap();
    let old: String = db
        .query_row("SELECT spec FROM hiai_team_runtime", [], |r| r.get(0))
        .unwrap();
    // Keep the manifest field order used by the published roster.
    let (left, right) = old.rsplit_once(r#","provision":"existing""#).unwrap();
    let spec = format!("{left}{right}");
    let address = format!("codex:{}", lab.right);
    db.execute(
        "UPDATE hiai_team_runtime SET spec=?,revision=?",
        params![spec, Uuid::new_v4().to_string()],
    )
    .unwrap();
    db.execute("DELETE FROM hiai_native_roles WHERE role='right'", [])
        .unwrap();
    db.execute("UPDATE peers SET source='team' WHERE address=?", [&address])
        .unwrap();
    db.execute("INSERT INTO hiai_team_bindings(address,slot,role,title,harness,instructions,verified_ms,active)
        VALUES(?,1,'right','right','codex','test',1,1)",[&address]).unwrap();
    db.execute(
        "INSERT INTO hiai_team_owned(address,role,observed_ms) VALUES(?,'right',1)",
        [&address],
    )
    .unwrap();
    for (key, version) in [("no-daemon", None), ("old", Some("0.8.5"))] {
        let _lease = version.map(|s| lab.worker(s));
        let doc = lab.call(
            None,
            &[
                "task",
                "create",
                "@right",
                "managed",
                "--criteria",
                "pending",
                "-k",
                key,
            ],
        );
        assert_eq!(doc["task"]["managed"]["status"], "pending", "{doc}");
        let id = doc["task"]["id"].as_str().unwrap();
        assert!(
            !lab.cmd(Some(&lab.right))
                .args(["task", "start", id, "-v", "1", "-k", "wrong"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(
            lab.call(None, &["task", "show", id])["task"]["managed"]["status"],
            "pending"
        );
        assert_eq!(lab.count(), 0);
    }
}

#[test]
fn sleeping_native_thread_uses_existing_deferred_wake_and_hook_once() {
    let lab = Lab::new();
    let codex = lab.home.join("codex");
    let path = codex
        .join("sessions")
        .join(format!("rollout-{}.jsonl", lab.left));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{}\n").unwrap();
    let index = Connection::open(codex.join("state_5.sqlite")).unwrap();
    index.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,cwd TEXT,rollout_path TEXT,
        source TEXT DEFAULT 'vscode',thread_source TEXT DEFAULT 'user',history_mode TEXT DEFAULT 'paginated',
        agent_path TEXT,attached_thread_parent_id TEXT,archived INTEGER DEFAULT 0,archived_at INTEGER);
        CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);").unwrap();
    index
        .execute(
            "INSERT INTO threads(id,cwd,rollout_path) VALUES(?,?,?)",
            params![lab.left, lab.root.to_str(), path.to_str()],
        )
        .unwrap();
    drop(index);
    lab.hook(&lab.left, "SessionEnd");
    let result = lab.create("sleep");
    assert_eq!(
        result["notifications"][0]["status"], "wake_deferred",
        "{result}"
    );
    let msg = lab.notice(result["task"]["id"].as_str().unwrap(), 1);
    assert!(
        lab.hook(&lab.left, "SessionStart")
            .to_string()
            .contains(&msg)
    );
    assert!(
        !lab.hook(&lab.left, "UserPromptSubmit")
            .to_string()
            .contains(&msg)
    );
    assert_eq!(lab.count(), 1);
}
