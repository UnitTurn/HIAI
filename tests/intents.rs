//! Exercise the real CLI with an isolated v2 mailbox. All identities are
//! synthetic. No host, global hook, model, polling loop or real profile.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use uuid::Uuid;
use wait_timeout::ChildExt;

const A: &str = "aaaa1111-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const B: &str = "bbbb2222-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const C: &str = "cccc3333-cccc-4ccc-8ccc-cccccccccccc";
const AGY: &str = "dddd4444-dddd-4ddd-8ddd-dddddddddddd";

fn addr(id: &str) -> String {
    if id == AGY {
        format!("agy-cli:{id}")
    } else {
        format!("codex:{id}")
    }
}

struct Lab {
    home: TempDir,
    project: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let project = home.path().join("intent project");
        fs::create_dir(&project).unwrap();
        let conversations = home.path().join(".gemini/antigravity-cli/conversations");
        fs::create_dir_all(&conversations).unwrap();
        fs::write(conversations.join(format!("{AGY}.db")), b"").unwrap();
        let lab = Self { home, project };
        lab.run(B, &["whoami"]);
        lab
    }
    fn cmd(&self, id: &str) -> Command {
        let home = self.home.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.current_dir(home)
            .env_clear()
            .arg("--project")
            .arg(&self.project)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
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
        if id == AGY {
            cmd.env("ANTIGRAVITY_CONVERSATION_ID", id);
        } else if !id.is_empty() {
            cmd.env("CODEX_THREAD_ID", id);
        }
        cmd
    }
    fn run(&self, who: &str, args: &[&str]) -> Value {
        decode(self.cmd(who).args(args).output().unwrap())
    }
    fn reject(&self, who: &str, args: &[&str]) {
        let out = self.cmd(who).args(args).output().unwrap();
        assert!(
            matches!(out.status.code(), Some(1 | 2)),
            "expected rejection before delivery: {out:?}"
        );
    }
    fn db(&self) -> Connection {
        Connection::open(self.project.join(".hiai/mail.sqlite3")).unwrap()
    }
    fn hook(&self, event: &str, turn: &str, watch: bool) -> Child {
        let agy = event == "PreInvocation";
        let mut cmd = self.cmd("");
        cmd.args(["hook", if agy { "agy" } else { "codex" }]);
        if watch {
            cmd.args(["--watch", "--seconds", "30"]);
        }
        let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
        let body = if agy {
            json!({"hookEventName":event,"conversationId":AGY,"rootConversationId":AGY})
        } else {
            json!({"hook_event_name":event,"session_id":B,"turn_id":turn})
        };
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        child
    }
    fn waiting(&self, args: &[&str]) -> (Child, String) {
        let mut child = self.cmd(A).args(args).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.starts_with("HIAI waiting "), "{line}");
        let id = line.split_whitespace().nth(2).unwrap().to_owned();
        (child, id)
    }
}

fn decode(out: Output) -> Value {
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
fn finish(mut child: Child) -> Value {
    if child
        .wait_timeout(Duration::from_secs(15))
        .unwrap()
        .is_none()
    {
        let _ = child.kill();
        let _ = child.wait();
        panic!("test child failed to complete");
    }
    decode(child.wait_with_output().unwrap())
}
fn id(row: &Value) -> &str {
    row["id"].as_str().unwrap()
}

#[test]
fn silent_mail_is_invisible_to_watchers_notice_batches_and_default_receipts() {
    let lab = Lab::new();
    let turn = Uuid::new_v4().to_string();
    finish(lab.hook("UserPromptSubmit", &turn, false));
    let watcher = lab.hook("UserPromptSubmit", &turn, true);
    let info = lab.run(A, &["send", &addr(B), "private info", "--silent"]);
    let progress = lab.run(
        A,
        &["send", &addr(B), "still working", "--kind", "progress"],
    );
    assert_eq!(info["kind"], "info");
    assert_eq!(progress["kind"], "progress");
    for m in [&info, &progress] {
        assert_eq!(m["silent"], true);
        assert_eq!(m["route"], "silent");
    }
    let task = lab.run(A, &["send", &addr(B), "normal", "--no-push"]);
    assert_eq!(task["kind"], "task");
    assert_eq!(task["silent"], false);
    let wake = finish(watcher).to_string();
    assert!(wake.contains(id(&task)) && !wake.contains(id(&info)) && !wake.contains(id(&progress)));
    for event in ["PostToolUse", "Stop"] {
        assert_eq!(finish(lab.hook(event, &turn, false)), json!({}));
    }
    let peers = lab.run(A, &["peers"]);
    let peer = peers["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["address"] == addr(B))
        .unwrap();
    assert_eq!(peer["unread"], 1);
    assert_eq!(peer["silent_unread"], 2);
    let batch = format!("{},{}", id(&task), id(&info));
    let only = lab.run(B, &["inbox", "--only", &batch]);
    assert_eq!(only["messages"].as_array().unwrap().len(), 1);
    assert_eq!(only["messages"][0]["id"], task["id"]);
    assert_eq!(lab.run(B, &["inbox"])["messages"], json!([]));
    lab.reject(B, &["inbox", "--silent", "--only", id(&info)]);
    lab.reject(B, &["inbox", "--silent", "--all"]);
    let rows = lab.run(B, &["inbox", "--silent", "--peek"]);
    assert_eq!(rows["messages"].as_array().unwrap().len(), 2);
    for row in rows["messages"].as_array().unwrap() {
        assert!(row["noticed_ms"].is_null() && row["read_ms"].is_null());
        assert!(row.get("reply_command").is_none());
    }
    lab.reject(C, &["read", id(&info)]);
    lab.reject(B, &["reply", id(&info), "unsolicited", "--no-push"]);
    assert_eq!(lab.run(B, &["read", id(&info)])["acknowledged"], true);
    let inbox = lab.run(B, &["inbox", "--silent"]);
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["id"], progress["id"]);
    let status = lab.run(A, &["status", id(&progress)]);
    assert!(status["noticed_ms"].is_null() && status["read_ms"].is_number());
    assert_eq!(lab.run(B, &["inbox", "--silent"])["messages"], json!([]));
}

#[test]
fn agy_inbox_skips_a_passive_result_but_notify_requests_a_real_notice() {
    let lab = Lab::new();
    assert_eq!(lab.run(AGY, &["whoami"])["address"], addr(AGY));
    let hidden = lab.run(A, &["send", &addr(AGY), "archive", "--kind", "result"]);
    let live = lab.run(
        A,
        &[
            "send",
            &addr(AGY),
            "please review",
            "--kind",
            "result",
            "--notify",
        ],
    );
    assert_eq!(hidden["silent"], true);
    assert_eq!(live["silent"], false);
    assert_eq!(live["route"], "hook_pending");
    let notice = finish(lab.hook("PreInvocation", "", false)).to_string();
    assert!(notice.contains(id(&live)) && !notice.contains(id(&hidden)));
    let inbox = lab.run(AGY, &["inbox"]);
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["id"], live["id"]);
    assert_eq!(
        lab.run(AGY, &["inbox", "--all", "--peek"])["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(lab.run(A, &["status", id(&hidden)])["read_ms"].is_null());
    lab.run(AGY, &["inbox", "--all"]);
    assert!(lab.run(A, &["status", id(&hidden)])["read_ms"].is_number());
}

#[test]
fn a_silent_ack_cannot_answer_ask_or_replace_a_crossed_question() {
    let lab = Lab::new();
    let (ask, request) = lab.waiting(&["ask", &addr(B), "request", "--no-push", "--timeout", "25"]);
    let ack = lab.run(B, &["send", &addr(A), "received", "--kind", "ack"]);
    assert_eq!(ack["route"], "silent");
    let question = lab.run(
        B,
        &[
            "send",
            &addr(A),
            "clarify",
            "--kind",
            "question",
            "--no-push",
        ],
    );
    let turn = finish(ask);
    assert_eq!(turn["kind"], "question");
    assert_eq!(turn["state"], "incoming");
    assert_eq!(turn["incoming"]["id"], question["id"]);
    let (resume, _) = lab.waiting(&[
        "reply",
        id(&question),
        "yes",
        "--resume",
        &request,
        "--timeout",
        "25",
        "--no-push",
    ]);
    lab.reject(B, &["reply", &request, "not the answer", "--silent"]);
    let result = lab.run(B, &["reply", &request, "final answer", "--no-push"]);
    assert_eq!(result["kind"], "result");
    assert_eq!(result["silent"], false);
    let done = finish(resume);
    assert_eq!(done["state"], "replied");
    assert_eq!(done["reply"]["id"], result["id"]);
    assert_eq!(
        lab.run(A, &["inbox", "--silent", "--peek"])["messages"][0]["id"],
        ack["id"]
    );
}

#[test]
fn a_key_covers_type_and_notification_policy_and_failure_rolls_back_registration() {
    let lab = Lab::new();
    let target = addr(B);
    let request = [
        "send",
        &target,
        "same body",
        "--key",
        "one",
        "--kind",
        "result",
    ];
    let workers: Vec<_> = (0..4)
        .map(|_| lab.cmd(A).args(request).spawn().unwrap())
        .collect();
    let rows: Vec<_> = workers.into_iter().map(finish).collect();
    assert_eq!(rows.iter().filter(|m| m["duplicate"] == false).count(), 1);
    assert!(
        rows.iter()
            .all(|m| m["id"] == rows[0]["id"] && m["silent"] == true)
    );
    lab.reject(
        A,
        &[
            "send",
            &target,
            "same body",
            "--key",
            "one",
            "--kind",
            "progress",
        ],
    );
    lab.reject(
        A,
        &[
            "send",
            &target,
            "same body",
            "--key",
            "one",
            "--kind",
            "result",
            "--notify",
        ],
    );
    let db = lab.db();
    let counted: i64 = db
        .query_row(
            "SELECT count(*) FROM messages m JOIN hiai_message_kinds k ON k.message_id=m.id
         WHERE m.route='silent' AND m.notice_at=0 AND m.read_at IS NULL
         AND k.silent=1 AND k.kind='result' AND k.recipient_role IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(counted, 1);
    db.execute_batch(
        "CREATE TRIGGER reject_kind BEFORE INSERT ON hiai_message_kinds
        BEGIN SELECT RAISE(ABORT,'fixture refused classification'); END;",
    )
    .unwrap();
    lab.reject(C, &["send", &target, "not committed", "--silent"]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM peers WHERE address=?",
            [addr(C)],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn legacy_v2_reads_and_retries_do_not_backfill_or_rewrite_history() {
    let lab = Lab::new();
    let target = addr(B);
    let request = ["send", &target, "old", "--no-push", "--key", "old-key"];
    let old = lab.run(A, &request);
    let reply = lab.run(B, &["reply", id(&old), "old reply", "--no-push"]);
    let db = lab.db();
    db.execute_batch("DROP TABLE hiai_message_kinds").unwrap();
    assert_eq!(lab.run(A, &["status", id(&old)])["kind"], "task");
    assert_eq!(
        lab.run(A, &["inbox", "--peek"])["messages"][0]["kind"],
        "result"
    );
    assert_eq!(
        lab.run(A, &["inbox", "--silent", "--peek"])["messages"],
        json!([])
    );
    assert_eq!(lab.run(A, &request)["id"], old["id"]);
    lab.reject(
        A,
        &[
            "send",
            &target,
            "old",
            "--no-push",
            "--key",
            "old-key",
            "--kind",
            "question",
        ],
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='hiai_message_kinds'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let alert = lab.run(A, &["send", &target, "new", "--kind", "alert", "--no-push"]);
    assert_eq!(alert["kind"], "alert");
    assert_eq!(alert["silent"], false);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    let classified: String = db
        .query_row("SELECT message_id FROM hiai_message_kinds", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(classified, id(&alert));
    assert_eq!(
        db.query_row("SELECT count(*) FROM hiai_message_kinds", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let legacy = lab.run(A, &["status", id(&reply)]);
    assert_eq!(legacy["kind"], "result");
    assert_eq!(legacy["silent"], false);
}

#[test]
fn recipient_role_is_the_published_role_at_insertion_not_the_current_alias() {
    let lab = Lab::new();
    let initial = "version=1\n[team]\nname='Test'\n[[members]]\nrole='writer'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n";
    let file = lab.project.join("team.toml");
    fs::write(&file, initial).unwrap();
    lab.run("", &["team", "bind", "writer", &addr(B)]);
    let before = lab.run(A, &["send", &addr(B), "draft", "--silent"]);
    assert_eq!(lab.run("", &["team", "up"])["handshakes"], 0);
    let then = lab.run(
        A,
        &["send", "@writer", "original", "--key", "first", "--silent"],
    );
    let answerable = lab.run(A, &["send", "@writer", "task", "--no-push"]);
    let reply = lab.run(B, &["reply", id(&answerable), "done", "--no-push"]);
    lab.run("", &["team", "unbind", "writer"]);
    fs::write(&file, initial.replace("writer", "editor")).unwrap();
    lab.run("", &["team", "bind", "editor", &addr(B)]);
    assert_eq!(lab.run("", &["team", "up"])["handshakes"], 0);
    let now = lab.run(A, &["send", "@editor", "latest", "--silent"]);
    let again = lab.run(
        A,
        &["send", "@editor", "original", "--key", "first", "--silent"],
    );
    assert_eq!(again["id"], then["id"]);
    lab.run("", &["team", "down"]);
    let stopped = lab.run(A, &["send", &addr(B), "stopped", "--silent"]);
    let db = lab.db();
    for (entry, expected) in [
        (&before, None),
        (&then, Some("writer")),
        (&answerable, Some("writer")),
        (&reply, None),
        (&now, Some("editor")),
        (&stopped, None),
    ] {
        let recorded: (Option<String>, String, bool) = db
            .query_row(
                "SELECT recipient_role,kind,silent FROM hiai_message_kinds WHERE message_id=?",
                params![id(entry)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(recorded.0.as_deref(), expected);
        assert_eq!(entry["kind"], recorded.1);
        assert_eq!(entry["silent"], recorded.2);
    }
}
