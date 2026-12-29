//! CLI round trip using only short-lived synthetic homes, threads and mail.
//! The fixture never invokes a provider or starts a daemon.
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const HOUR: i64 = 3_600_000;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn stamp(at: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(at)
        .unwrap()
        .to_rfc3339()
}

struct Lab {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    lead: String,
    dev: String,
    qa: String,
    log: PathBuf,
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
            "TMP",
            "TEMP",
            "TMPDIR",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            c.env(name, &self.home);
        }
        c.env("CODEX_HOME", self.home.join("codex")).env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            self.home.join("absent/codex.exe"),
        );
        c
    }

    fn call(&self, args: &[&str]) -> Value {
        let result = self.cmd().args(args).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        serde_json::from_slice(&result.stdout).unwrap()
    }

    fn bind(&self, role: &str, host: &str, id: &str) {
        let payload = json!({"hook_event_name":if host=="codex" {"UserPromptSubmit"} else {"PreInvocation"},
            "session_id":id, "turn_id":"fixture", "cwd":self.root});
        let mut hook = self
            .cmd()
            .args(["hook", host])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        hook.stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        assert!(hook.wait().unwrap().success());
        self.call(&["team", "bind", role, &format!("{host}:{id}")]);
    }

    fn new() -> Self {
        let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = temp.path().join("fixture");
        let home = temp.path().join("home");
        let lead = Uuid::new_v4().to_string();
        let log = home.join(format!("codex/sessions/rollout-{lead}.jsonl"));
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, b"").unwrap();
        let db = Connection::open(home.join("codex/state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads(id TEXT PRIMARY KEY,cwd TEXT,rollout_path TEXT,
             source TEXT DEFAULT 'vscode',thread_source TEXT DEFAULT 'user',history_mode TEXT DEFAULT 'paginated',
             agent_path TEXT,attached_thread_parent_id TEXT,archived INTEGER DEFAULT 0,archived_at INTEGER);
             CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);"
        ).unwrap();
        db.execute(
            "INSERT INTO threads(id,cwd,rollout_path) VALUES(?,?,?)",
            params![lead, root.to_str(), log.to_str()],
        )
        .unwrap();
        drop(db);
        let lab = Self {
            _temp: temp,
            root,
            home,
            lead,
            log,
            dev: Uuid::new_v4().to_string(),
            qa: Uuid::new_v4().to_string(),
        };
        lab.call(&["install", "--global"]);
        lab.call(&["init"]);
        let members = [
            ("lead", "codex", &lab.lead),
            ("dev", "agy", &lab.dev),
            ("qa", "agy", &lab.qa),
        ];
        let mut text = String::from("version=1\n[team]\nname='demo'\n");
        for (role, host, _) in members {
            text.push_str(&format!(
                "[[members]]\nrole='{role}'\nharness='{host}'\nmode='existing'\ninstructions='fixture'\n"
            ));
        }
        fs::write(lab.root.join("team.toml"), text).unwrap();
        for (role, host, id) in members {
            lab.bind(role, host, id);
        }
        assert_eq!(lab.call(&["team", "up"])["state"], "ready");
        lab
    }

    fn codex(&self, time: i64, key: &str) {
        let event = json!({"timestamp":stamp(time),"type":"token_usage_record","payload":{
            "thread_id":self.lead,"turn_id":self.lead,"response_id":key,"model":"gpt-6.3-astra",
            "usage":{"input_tokens":30,"cached_input_tokens":10,"output_tokens":4,"total_tokens":34}
        }});
        let mut file = fs::OpenOptions::new().append(true).open(&self.log).unwrap();
        writeln!(file, "{event}").unwrap();
    }

    fn mail(&self) -> Connection {
        Connection::open(self.root.join(".hiai/mail.sqlite3")).unwrap()
    }
}

#[test]
fn cli_clips_both_windows_isolates_rebinding_and_keeps_communication_independent() {
    let lab = Lab::new();
    let clock = now();
    let first = clock - 3 * HOUR;
    let common = clock - HOUR / 2;
    let db = lab.mail();
    db.execute(
        "UPDATE hiai_native_roles SET bound_ms=CASE role WHEN 'qa' THEN ?1 ELSE ?2 END",
        [common, first],
    )
    .unwrap();
    let lead = format!("codex:{}", lab.lead);
    let dev = format!("agy:{}", lab.dev);
    let qa = format!("agy:{}", lab.qa);
    let mail = |from: &str, to: &str, at: i64, route: &str, parent: Option<&str>| {
        let id = Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO messages(id,sender,dest,body,created,route,parent)
            VALUES(?,?,?,'opaque-fixture',?,?,?)",
            params![id, from, to, at, route, parent],
        )
        .unwrap();
        id
    };
    let early = mail(&lead, &dev, first + 1, "stored", None);
    let parent = mail(&dev, &lead, clock - HOUR, "stored", None);
    mail(&lead, &dev, common, "stored", Some(&parent));
    mail(&dev, &qa, common + 1, "silent", None);
    let snapshot = || {
        db.query_row(
            "SELECT count(*),count(read_at),count(notice_at),
             (SELECT sum(touched) FROM peers) FROM messages",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .unwrap()
    };
    let before = snapshot();
    lab.codex(first - 1, "resp_old");
    lab.codex(first + 1, "resp_a");
    lab.codex(clock - HOUR, "resp_b");
    lab.codex(common, "resp_c");
    let file = lab.home.join(format!(
        ".gemini/antigravity/brain/{}/.system_generated/logs/transcript.jsonl",
        lab.dev
    ));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let step = json!({"step_index":1,"created_at":stamp(common-1),"model":"example-hydrogen",
        "source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
        "input_tokens":4,"cache_read_tokens":8,"output_tokens":2});
    fs::write(file, format!("{step}\n")).unwrap();
    let value = lab.call(&["usage", "--hours", "2"]);
    assert_eq!(value["totals"]["calls"], 3);
    let window = &value["workload"]["window"];
    let shared = &value["workload"]["common"];
    assert_eq!(
        window["from_ms"],
        value["as_of_ms"].as_i64().unwrap() - 2 * HOUR
    );
    assert_eq!(shared["from_ms"], common);
    assert_eq!(window["messages"], 3);
    assert_eq!(window["lead_messages"], 2);
    assert_eq!(window["lateral_messages"], 1);
    assert_eq!(window["roles"][0]["calls"], 2);
    assert_eq!(window["roles"][0]["coverage"], "exact");
    assert_eq!(window["roles"][0]["observed_turns"], 1);
    assert_eq!(window["roles"][1]["partners"], 2);
    assert_eq!(window["roles"][1]["requests_sent"], 1);
    assert_eq!(window["roles"][1]["total_tokens"], 14);
    assert_eq!(shared["messages"], 2);
    assert_eq!(shared["roles"][0]["calls"], 1);
    assert_eq!(shared["roles"][0]["requests_sent"], 0);
    assert_eq!(shared["roles"][1]["calls"], 0);
    assert!(shared["roles"][1]["observed_turns"].is_null());
    for roles in [&value["roles"], &window["roles"], &shared["roles"]] {
        assert_eq!(roles[2]["coverage"], "unavailable");
        assert!(roles[2]["calls"].is_null());
    }
    assert_eq!(shared["roles"][2]["received"], 1);
    assert_eq!(shared["partial"], true);
    let all = lab.call(&["usage"]);
    assert_eq!(all["workload"]["window"]["from_ms"], first);
    assert_eq!(all["workload"]["window"]["messages"], 4);
    assert_eq!(all["roles"][0]["calls"], 3);
    for hidden in [
        &lab.lead[..],
        &lab.dev,
        &lab.qa,
        "opaque-fixture",
        "resp_old",
        "rollout-",
    ] {
        assert!(!all.to_string().contains(hidden));
    }
    assert_eq!(snapshot(), before);

    // The ordinary cwd check rejects this idle peer. The metering-only
    // fallback must retain the specific denial without exposing old counts.
    let index = Connection::open(lab.home.join("codex/state_5.sqlite")).unwrap();
    index
        .execute(
            "UPDATE threads SET cwd=?",
            [lab.root.parent().unwrap().to_str()],
        )
        .unwrap();
    db.execute("UPDATE peers SET lifecycle='idle' WHERE address=?", [&lead])
        .unwrap();
    let denied = lab.call(&["usage"]);
    for roles in [
        &denied["roles"],
        &denied["workload"]["window"]["roles"],
        &denied["workload"]["common"]["roles"],
    ] {
        assert_eq!(roles[0]["coverage"], "membership_unverified");
        assert_eq!(roles[0]["status"], "unavailable");
        assert!(roles[0]["calls"].is_null());
    }
    assert_eq!(denied["workload"]["window"]["messages"], 4);
    index
        .execute("UPDATE threads SET cwd=?", [lab.root.to_str()])
        .unwrap();
    drop(index);
    db.execute(
        "UPDATE peers SET lifecycle='active' WHERE address=?",
        [&lead],
    )
    .unwrap();

    // Return the same thread to the same role. Neither the prior ledger nor
    // a delayed reply to the old generation belongs to this assignment.
    lab.bind("lead", "codex", &Uuid::new_v4().to_string());
    lab.call(&["team", "bind", "lead", &lead]);
    let rebound: i64 = db
        .query_row(
            "SELECT bound_ms FROM hiai_native_roles WHERE role='lead'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE messages SET created=? WHERE id=?",
        params![rebound, early],
    )
    .unwrap();
    mail(&dev, &lead, rebound, "stored", Some(&early));
    mail(&lead, &dev, rebound, "stored", None);
    lab.codex(rebound, "resp_new");
    let current = lab.call(&["usage"]);
    assert_eq!(current["roles"][0]["calls"], 1);
    assert_eq!(current["workload"]["window"]["messages"], 2);
    assert_eq!(current["workload"]["common"]["messages"], 1);
    assert_eq!(current["workload"]["common"]["from_ms"], rebound);
    assert_eq!(current["workload"]["common"]["roles"][0]["sent"], 1);
    lab.call(&["detach"]);
    assert!(!lab.cmd().arg("usage").output().unwrap().status.success());
}
