//! A real turn outlives the first asynchronous hook. Drive the actual CLI and
//! OS wakeup without a Codex installation, accounts, sleeps or command polling.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use uuid::Uuid;
use wait_timeout::ChildExt;

const SUBMIT: &str = "UserPromptSubmit";
const POST: &str = "PostToolUse";
const STOP: &str = "Stop";
const BODY: &str = "private-turn-payload";

struct Lab {
    home: TempDir,
    root: PathBuf,
    codex: Uuid,
    sender: Uuid,
}

impl Lab {
    fn new() -> Self {
        let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = home.path().join("isolated project");
        fs::create_dir(&root).unwrap();
        Self {
            home,
            root,
            codex: Uuid::new_v4(),
            sender: Uuid::new_v4(),
        }
    }

    fn cmd(&self) -> Command {
        let home = self.home.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        // CARGO_TARGET_TMPDIR may itself be inside an enrolled checkout.
        // Never let discovery walk past the isolated project.
        cmd.current_dir(&self.root)
            .arg("--project")
            .arg(&self.root)
            .env_clear();
        for name in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for name in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TMP",
            "TEMP",
            "TMPDIR",
            "PATH",
        ] {
            cmd.env(name, home);
        }
        // Even a regression that tries native queue must fail locally.
        cmd.env("CODEX_HOME", home.join(".codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("absent/codex.exe"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn sender(&self) -> Command {
        let mut cmd = self.cmd();
        cmd.env("ANTIGRAVITY_CONVERSATION_ID", self.sender.to_string());
        cmd
    }

    fn hook(&self, event: &str, turn: Uuid, watch: bool) -> Child {
        let mut cmd = self.cmd();
        cmd.args(["hook", "codex"]);
        if watch {
            // Longer than finish()'s deadline: a final sweep at lease expiry
            // must not masquerade as an immediate wakeup or stale rejection.
            cmd.args(["--watch", "--seconds", "20"]);
        }
        let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
        let body = json!({
            "cwd": self.root, "session_id": self.codex.to_string(),
            "hook_event_name": event, "turn_id": turn.to_string()
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        child
    }

    fn emit(&self, event: &str, turn: Uuid) -> Value {
        finish(self.hook(event, turn, false))
    }

    fn start(&self) -> Uuid {
        let turn = Uuid::new_v4();
        let out = self.emit(SUBMIT, turn);
        assert!(out.get("decision").is_none());
        turn
    }

    fn send(&self, label: &str, local: bool) -> Value {
        let mut cmd = self.sender();
        cmd.args(["send", "codex", &format!("{BODY}-{label}")]);
        if local {
            cmd.arg("--no-push");
        }
        decode(cmd.output().unwrap())
    }

    fn pending(&self, label: &str) -> String {
        // Deliberately omit --no-push. With no watcher left, only the active
        // turn can prevent a second, interrupting native queue operation.
        let report = self.send(label, false);
        assert_eq!(report["route"], "hook_pending", "{report}");
        id(&report)
    }

    fn status(&self, id: &str) -> Value {
        let out = self.sender().args(["status", id]).output().unwrap();
        if out.status.code() == Some(3) {
            assert!(out.stderr.is_empty());
            let row: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(row["id"], id);
            assert_eq!(row["route"], "delivery_unknown");
            return row;
        }
        decode(out)
    }

    fn lifecycle(&self) -> String {
        let peers = decode(self.cmd().arg("peers").output().unwrap());
        let address = format!("codex:{}", self.codex);
        let row = peers["peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["address"] == address)
            .unwrap();
        row["lifecycle"].as_str().unwrap().to_owned()
    }

    fn inbox(&self) -> Vec<Value> {
        decode(
            self.cmd()
                .env("CODEX_THREAD_ID", self.codex.to_string())
                .args(["inbox", "--peek"])
                .output()
                .unwrap(),
        )["messages"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn decode(out: Output) -> Value {
    // Hook failures also return exit 0 and {}. Never mistake stderr for a
    // successfully ignored obsolete event.
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn finish(mut child: Child) -> Value {
    if child
        .wait_timeout(Duration::from_secs(10))
        .unwrap()
        .is_none()
    {
        let _ = child.kill();
        let _ = child.wait();
        panic!("hook or sender did not complete within the test deadline");
    }
    decode(child.wait_with_output().unwrap())
}

fn id(report: &Value) -> String {
    let text = report["id"].as_str().unwrap();
    Uuid::parse_str(text).unwrap();
    text.to_owned()
}

fn notice(out: &Value) -> &str {
    if out == &json!({}) {
        return "";
    }
    let text = if out["decision"] == "block" {
        out["reason"].as_str().unwrap()
    } else {
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
    };
    assert!(!text.contains(BODY), "hook forwarded raw message content");
    text
}

fn once(id: &str, events: &[&Value]) {
    // A single notice may mention its ID twice (description and read command).
    let count = events.iter().filter(|out| notice(out).contains(id)).count();
    assert_eq!(count, 1, "expected one hook response for {id}: {events:?}");
}

#[test]
fn watcher_exit_does_not_end_turn_and_later_messages_wait_for_safe_points() {
    let lab = Lab::new();
    let turn = lab.start();
    let watch = lab.hook(SUBMIT, turn, true);
    let first = id(&lab.send("wake", true));
    let wake = finish(watch);
    assert!(notice(&wake).contains(&first));

    let second = lab.pending("after-watch");
    let before = lab.status(&second);
    assert_eq!(before["route"], "hook_pending");
    assert!(before["noticed_ms"].is_null() && before["read_ms"].is_null());
    let post = lab.emit(POST, turn);
    assert!(notice(&post).contains(&second));
    let third = lab.pending("before-stop");
    let stop = lab.emit(STOP, turn);
    assert_eq!(stop["decision"], "block");
    assert!(notice(&stop).contains(&third));
    let again = lab.emit(STOP, turn);
    assert_eq!(again, json!({}));
    for id in [&first, &second, &third] {
        once(id, &[&wake, &post, &stop, &again]);
        let after = lab.status(id);
        assert!(after["noticed_ms"].is_number() && after["read_ms"].is_null());
    }
    assert_eq!(lab.inbox().len(), 3);
}

#[test]
fn concurrent_same_key_and_competing_callbacks_only_notify_once() {
    let lab = Lab::new();
    let turn = lab.start();
    // Keep stdin open until every sender has been spawned.
    let mut writers: Vec<_> = (0..6)
        .map(|_| {
            lab.sender()
                .args(["send", "codex", "-", "--key", "one-operation"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for writer in &mut writers {
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(BODY.as_bytes())
            .unwrap();
    }
    let reports: Vec<_> = writers.into_iter().map(finish).collect();
    let message = id(&reports[0]);
    assert!(reports.iter().all(|r| id(r) == message));
    assert_eq!(
        reports.iter().filter(|r| r["duplicate"] == false).count(),
        1
    );
    assert_eq!(lab.status(&message)["route"], "hook_pending");
    let a = lab.hook(POST, turn, false);
    let b = lab.hook(POST, turn, false);
    let events = [finish(a), finish(b), lab.emit(STOP, turn)];
    once(&message, &[&events[0], &events[1], &events[2]]);
    assert_eq!(lab.inbox().len(), 1);
}

#[test]
fn a_single_stop_accounts_for_backlog_larger_than_sixteen_without_replays() {
    let lab = Lab::new();
    let turn = lab.start();
    let ids: Vec<_> = (0..19)
        .map(|n| lab.pending(&format!("batch-{n}")))
        .collect();
    let stop = lab.emit(STOP, turn);
    assert_eq!(stop["decision"], "block");
    let late = lab.emit(POST, turn);
    let next = lab.emit(SUBMIT, Uuid::new_v4());
    for id in &ids {
        assert!(notice(&stop).contains(id), "Stop skipped {id}");
        once(id, &[&stop, &late, &next]);
    }
    assert_eq!(lab.inbox().len(), ids.len());
}

#[test]
fn late_old_callbacks_neither_claim_a_new_turn_nor_revive_a_stopped_one() {
    let lab = Lab::new();
    let old = lab.start();
    let current = lab.start();
    let first = lab.pending("current");
    for event in [POST, STOP, POST] {
        assert_eq!(lab.emit(event, old), json!({}));
    }
    for event in [SUBMIT, POST] {
        assert_eq!(finish(lab.hook(event, old, true)), json!({}));
    }
    assert_eq!(lab.lifecycle(), "active");
    assert!(lab.status(&first)["noticed_ms"].is_null());
    let second = lab.pending("still-active");
    let post = lab.emit(POST, current);
    assert!(notice(&post).contains(&first) && notice(&post).contains(&second));
    assert_eq!(lab.emit(STOP, current), json!({}));
    // Late events from *both* generations must respect the completed turn.
    let local = lab.send("offline-local", true);
    assert_eq!(local["route"], "stored");
    let held = id(&local);
    assert_eq!(lab.emit(STOP, old), json!({}));
    for turn in [current, old] {
        assert_eq!(lab.emit(POST, turn), json!({}));
        assert_eq!(finish(lab.hook(SUBMIT, turn, true)), json!({}));
    }
    assert_eq!(lab.lifecycle(), "idle");
    assert!(lab.status(&held)["noticed_ms"].is_null());
    let next = lab.emit(SUBMIT, Uuid::new_v4());
    assert!(notice(&next).contains(&held));
    once(&first, &[&post, &next]);
    once(&second, &[&post, &next]);
}

#[test]
fn local_only_and_previously_reserved_native_notices_do_not_compete() {
    let lab = Lab::new();
    let turn = lab.start();
    let queued = id(&lab.send("already-queued", true));
    let unknown = id(&lab.send("already-dispatched", true));
    // Seed only historical outcomes in the disposable mailbox. No host CLI,
    // network, or fake queue service is needed for this compatibility case.
    {
        let db = Connection::open(lab.root.join(".hiai/mail.sqlite3")).unwrap();
        for (id, route) in [(&queued, "codex_queued"), (&unknown, "delivery_unknown")] {
            let n = db.execute(
                "UPDATE messages SET route=?, notice_at=created WHERE id=? AND notice_at IS NULL",
                params![route, id],
            ).unwrap();
            assert_eq!(n, 1);
        }
    }
    let local = lab.send("only-local", true);
    assert_eq!(local["route"], "stored");
    let next = lab.pending("only-batch");
    let post = lab.emit(POST, turn);
    let stop = lab.emit(STOP, turn);
    once(&id(&local), &[&post, &stop]);
    once(&next, &[&post, &stop]);
    let batch = format!("{},{}", id(&local), next);
    assert!(notice(&post).contains(&format!("inbox --only '{batch}'")));
    let take = || {
        lab.cmd()
            .env("CODEX_THREAD_ID", lab.codex.to_string())
            .args(["inbox", "--only", &batch])
            .spawn()
            .unwrap()
    };
    let (a, b) = (take(), take());
    let mut receipts = [finish(a), finish(b)];
    receipts.sort_by_key(|r| r["messages"].as_array().unwrap().len());
    assert_eq!(receipts[0]["messages"], json!([]));
    let rows = &receipts[1];
    assert_eq!(rows["messages"].as_array().unwrap().len(), 2);
    assert_eq!(rows["messages"][0]["id"], id(&local));
    assert_eq!(rows["messages"][1]["id"], next);
    assert_eq!(finish(take())["messages"], json!([]));
    for held in [&queued, &unknown] {
        assert!(!notice(&post).contains(held) && !notice(&stop).contains(held));
        assert!(lab.status(held)["read_ms"].is_null());
    }
}

#[test]
fn simultaneous_ordinary_inbox_reads_share_one_receipt() {
    let lab = Lab::new();
    let _turn = lab.start();
    let first = lab.pending("inbox-first");
    let second = lab.pending("inbox-second");
    let take = || {
        lab.cmd()
            .env("CODEX_THREAD_ID", lab.codex.to_string())
            .arg("inbox")
            .spawn()
            .unwrap()
    };
    let readers = [take(), take()];
    let ids: Vec<_> = readers
        .into_iter()
        .map(finish)
        .flat_map(|out| {
            out["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(id)
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(ids, [first, second]);
}
