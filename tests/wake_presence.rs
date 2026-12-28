//! CLI coverage of persistent Codex eligibility. Hooks, profiles, both SQLite
//! databases and the simulated writer belong to a private temporary fixture.
//! Never launch a host, resume a thread or push a notification.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;
use uuid::Uuid;

struct Lab {
    state: Connection,
    home: PathBuf,
    root: PathBuf,
    codex: PathBuf,
    rollout: PathBuf,
    id: String,
    address: String,
    _tmp: TempDir,
}

fn decode(out: Output) -> Value {
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

impl Lab {
    fn new() -> Self {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let home = tmp.path().join("temporary home");
        let root = tmp.path().join("测试项目");
        let codex = home.join("isolated-codex");
        let sessions = codex.join("sessions").join("2026").join("12").join("28");
        for dir in [&sessions, &codex.join("thread-writer-locks"), &root] {
            fs::create_dir_all(dir).unwrap();
        }
        let id = Uuid::new_v4().to_string();
        let address = format!("codex:{id}");
        let rollout = sessions.join(format!("rollout-2026-12-28T01-02-03-{id}.jsonl"));
        fs::write(&rollout, b"opaque, no transcript").unwrap();
        let state = Connection::open(codex.join("state_5.sqlite")).unwrap();
        state
            .execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, cwd TEXT, rollout_path TEXT,
                source TEXT DEFAULT 'vscode', thread_source TEXT DEFAULT 'user',
                history_mode TEXT DEFAULT 'paginated', archived INTEGER DEFAULT 0,
                archived_at INTEGER, agent_path TEXT, attached_thread_parent_id TEXT);
             CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);",
            )
            .unwrap();
        state
            .execute(
                "INSERT INTO threads(id,cwd,rollout_path) VALUES(?,?,?)",
                params![id, root.to_str(), rollout.to_str()],
            )
            .unwrap();
        let lab = Self {
            state,
            home,
            root,
            codex,
            rollout,
            id,
            address,
            _tmp: tmp,
        };
        // Scope the authorization to this disposable project, not the user.
        lab.run(&["install"]);
        fs::write(lab.root.join("team.toml"),
            "version=1\n[team]\nname='Fixture'\n[[members]]\nrole='writer'\nharness='codex'\nmode='existing'\ninstructions='fixture only'\n").unwrap();
        let turn = Uuid::new_v4().to_string();
        lab.hook("SessionStart", &turn);
        lab.hook("UserPromptSubmit", &turn);
        lab.run(&["team", "bind", "@writer", &lab.address]);
        let up = lab.run(&["team", "up"]);
        assert_eq!(up["created"], 0);
        assert_eq!(up["handshakes"], 0);
        lab.hook("SessionEnd", &turn);
        lab
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.current_dir(&self.home)
            .env_clear()
            .arg("--project")
            .arg(&self.root);
        for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "TMP",
            "TEMP",
            "TMPDIR",
            "PATH",
        ] {
            cmd.env(key, &self.home);
        }
        cmd.env("CODEX_HOME", &self.codex).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("missing").join("codex.exe"),
        );
        cmd
    }
    fn run(&self, args: &[&str]) -> Value {
        decode(self.cmd().args(args).output().unwrap())
    }
    fn hook(&self, event: &str, turn: &str) -> Value {
        let mut child = self
            .cmd()
            .args(["hook", "codex"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let data =
            json!({"cwd": self.root,"session_id":self.id,"hook_event_name":event,"turn_id":turn});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(data.to_string().as_bytes())
            .unwrap();
        decode(child.wait_with_output().unwrap())
    }
    fn check(&self, lifecycle: &str, phase: &str) {
        let peers = self.run(&["peers"]);
        let current = peers["peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["address"] == self.address)
            .unwrap();
        assert_eq!(current["lifecycle"], lifecycle, "{current}");
        let team = self.run(&["team", "status"]);
        let member = &team["members"][0];
        assert_eq!(member["address"], self.address);
        assert_eq!(member["phase"], phase, "{member}");
        assert_eq!(member["lifecycle"], lifecycle);
        assert_eq!(team["sleeping"], u64::from(phase == "sleeping"));
        assert_eq!(team["offline"], u64::from(phase == "offline"));
    }
}

#[test]
fn sleeping_role_can_store_mail_and_writer_hints_never_change_the_last_hook() {
    let lab = Lab::new();
    lab.check("sleeping", "sleeping");
    let msg = decode(
        lab.cmd()
            .env("ANTIGRAVITY_CONVERSATION_ID", Uuid::new_v4().to_string())
            .args(["send", "@writer", "local fixture message", "--no-push"])
            .output()
            .unwrap(),
    );
    assert_eq!(msg["to"], lab.address);
    assert_eq!(msg["route"], "stored");
    #[cfg(windows)]
    {
        let path = lab
            .codex
            .join("thread-writer-locks")
            .join(format!("{}.lock", lab.id));
        let simulated_writer = fs::File::create(&path).unwrap();
        simulated_writer.lock().unwrap();
        lab.check("present", "ready");
        drop(simulated_writer);
        // Keep the unlocked file: its existence alone is not a live writer.
        lab.check("sleeping", "sleeping");
    }
    let db = Connection::open_with_flags(
        lab.root.join(".hiai").join("mail.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let actual: String = db
        .query_row(
            "SELECT lifecycle FROM peers WHERE address=?",
            [&lab.address],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(actual, "ended");
    drop(db);
    let out = lab.hook("UserPromptSubmit", &Uuid::new_v4().to_string());
    assert!(out.to_string().contains(msg["id"].as_str().unwrap()));
    lab.check("active", "ready");
}

#[test]
fn existing_queue_defers_duplicate_sends_until_one_native_hook_claims_them() {
    let lab = Lab::new();
    lab.check("sleeping", "sleeping");
    let queue = Connection::open(lab.codex.join("queue_1.sqlite")).unwrap();
    queue
        .execute("CREATE TABLE queued_items(thread_id TEXT NOT NULL)", [])
        .unwrap();
    queue
        .execute("INSERT INTO queued_items VALUES(?)", [&lab.id])
        .unwrap();

    // A missing host would also yield wake_deferred. Give the CLI a valid
    // executable that rejects "queue" instead. Starting it would produce
    // delivery_unknown, exposing a regression without ever running Codex.
    let stand_in = lab.home.join("codex.exe");
    fs::copy(env!("CARGO_BIN_EXE_hiai"), &stand_in).unwrap();
    let sender = Uuid::new_v4().to_string();
    let send = || {
        decode(
            lab.cmd()
                .env("ANTIGRAVITY_CONVERSATION_ID", &sender)
                .env("CODEX_APP_RUNTIME_CLI_PATH", &stand_in)
                .args([
                    "send",
                    "@writer",
                    "private fixture body",
                    "--key",
                    "one-wake",
                ])
                .output()
                .unwrap(),
        )
    };
    let first = send();
    assert_eq!(first["to"], lab.address);
    assert_eq!(first["route"], "wake_deferred");
    assert_eq!(first["duplicate"], false);
    let id = first["id"].as_str().unwrap();
    let retried = send();
    assert_eq!(retried["duplicate"], true);
    assert_eq!(retried["id"], id);
    assert_eq!(retried["route"], "wake_deferred");

    let mail = Connection::open_with_flags(
        lab.root.join(".hiai").join("mail.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let receipt = || {
        mail.query_row(
            "SELECT route,notice_at,read_at FROM messages WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(receipt(), ("wake_deferred".to_owned(), None, None));
    let turn = Uuid::new_v4().to_string();
    let submit = lab.hook("UserPromptSubmit", &turn);
    let text = submit["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(text.contains(id) && !text.contains("private fixture body"));
    let after = receipt();
    assert_eq!(after.0, "hook_notice");
    assert!(after.1.is_some() && after.2.is_none());
    assert_eq!(lab.hook("Stop", &turn), json!({}));
    assert_eq!(receipt(), after);
    let saved: String = queue
        .query_row("SELECT thread_id FROM queued_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(saved, lab.id);
}

#[test]
fn archived_wrong_project_or_deleted_targets_stay_offline() {
    let lab = Lab::new();
    lab.state
        .execute("UPDATE threads SET archived=1", [])
        .unwrap();
    lab.check("ended", "offline");
    lab.state
        .execute("UPDATE threads SET archived=0,cwd=?", [lab.home.to_str()])
        .unwrap();
    lab.check("ended", "offline");
    lab.state
        .execute("UPDATE threads SET cwd=?", [lab.root.to_str()])
        .unwrap();
    fs::remove_file(&lab.rollout).unwrap();
    lab.check("ended", "offline");
    fs::write(&lab.rollout, b"fixture").unwrap();
    lab.state.execute("DELETE FROM threads", []).unwrap();
    lab.check("ended", "offline");
}

#[test]
fn removing_project_hooks_revokes_recovery_even_with_a_matching_index() {
    let lab = Lab::new();
    lab.check("sleeping", "sleeping");
    lab.run(&["uninstall"]);
    lab.check("ended", "offline");
}
