mod coord_support;
use coord_support::{LEAD, Lab, OTHER, OWNER};
use serde_json::{Value, json};
use std::fs::{self, File};
use uuid::Uuid;

impl Lab {
    // Simulate a stopped-after-commit worker by holding only the synthetic
    // capability lock. No daemon process is started, stopped or signalled.
    fn deferred(&self) -> File {
        let dir = self.home.join(".hiai-user/daemon");
        fs::create_dir_all(&dir).unwrap();
        let lease = File::create(dir.join("worker.lock")).unwrap();
        lease.try_lock().unwrap();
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
        lease
    }

    fn messages(&self) -> i64 {
        self.db()
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap()
    }
    fn notice(&self, item: &str, version: i64) -> String {
        self.db()
            .query_row(
                "SELECT message_id FROM hiai_task_notices WHERE task_id=? AND version=?",
                rusqlite::params![item, version],
                |r| r.get(0),
            )
            .unwrap()
    }
    fn report(&self, task: &str, kind: &str) -> Value {
        self.call(
            OWNER,
            &[
                "coord",
                "report",
                task,
                "--kind",
                kind,
                "--summary",
                "private-sample",
                "--evidence",
                "proof-sample",
                "-v",
                "2",
                "-k",
                kind,
            ],
        )
    }
}

#[test]
fn coord_notice_single_reviewer_answer_and_no_question_echo() {
    let lab = Lab::new();
    let task = lab.working();
    let before = lab.messages();
    assert_eq!(lab.report(&task, "progress")["report"]["state"], "posted");
    assert_eq!(lab.messages(), before);
    let change = lab.report(&task, "blocker");
    assert!(change.get("notice_ids").is_none());
    assert_eq!(
        change["notifications"],
        json!([{"role":"lead","status":"hook_pending"}]),
        "{change}"
    );
    let report = change["report"]["id"].as_str().unwrap();
    let msg = lab.notice(report, 1);
    let read = lab.call(LEAD, &["read", &msg]);
    assert_eq!(read["coord_notice"]["id"], report);
    assert_eq!(
        read["coord_notice"]["context_command"],
        format!("task context {task}")
    );
    assert_eq!(
        read["coord_notice"]["command"],
        format!("coord reports {task}")
    );
    assert!(read.get("reply_command").is_none());
    assert!(!read.to_string().contains("-sample"));
    assert_eq!(
        lab.call(LEAD, &["coord", "reports", "--pending"])["reports"][0]["id"],
        report
    );
    for actor in [OWNER, OTHER] {
        assert_eq!(
            lab.call(actor, &["coord", "reports", "--pending"])["reports"],
            json!([])
        );
    }
    let args = [
        "coord",
        "answer",
        report,
        "--answer",
        "answer-sample",
        "-v",
        "1",
        "-k",
        "resolve",
    ];
    assert!(
        !lab.command(OTHER)
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    );
    let hold = lab.deferred();
    let answered = lab.call(LEAD, &args);
    assert_eq!(
        answered["notifications"],
        json!([{"role":"worker","status":"pending"}])
    );
    drop(hold);
    // Replaying the earlier question cannot send someone else's answer.
    assert_eq!(lab.report(&task, "blocker")["notifications"], json!([]));
    assert_eq!(lab.messages(), before + 1);
    let reply = lab.call(LEAD, &args);
    assert_eq!(reply["duplicate"], true);
    assert_eq!(
        reply["notifications"],
        json!([{"role":"worker","status":"hook_pending"}])
    );
    assert_eq!(lab.call(LEAD, &args)["notifications"], json!([]));
    assert_eq!(lab.messages(), before + 2);
    let ack = lab.call(OWNER, &["read", &lab.notice(report, 2)]);
    assert_eq!(ack["coord_notice"]["version"], 2);
    assert!(!ack.to_string().contains("-sample"));
    let old = lab.call(LEAD, &["read", &msg]);
    assert_eq!(old["coord_notice"], json!({"status":"stale"}));
    let current = lab.call(OWNER, &["coord", "reports", &task]);
    assert_eq!(current["task"]["version"], 2);
    assert_eq!(
        lab.call(LEAD, &["coord", "reports", "--pending"])["reports"],
        json!([])
    );
}

#[test]
fn coord_notice_concurrent_replay_recovers_once_and_never_resends_unknown() {
    let lab = Lab::new();
    let task = lab.working();
    let before = lab.messages();
    let lease = lab.deferred();
    let written = lab.report(&task, "decision");
    assert_eq!(written["notifications"][0]["status"], "pending");
    let report = written["report"]["id"].as_str().unwrap();
    let message = lab.notice(report, 1);
    drop(lease);
    lab.call(LEAD, &["coord", "reports", &task]);
    lab.call(OWNER, &["coord", "events"]);
    assert_eq!(lab.messages(), before);
    let outcomes = std::thread::scope(|s| {
        let first = s.spawn(|| lab.report(&task, "decision"));
        let second = lab.report(&task, "decision");
        [first.join().unwrap(), second]
    });
    assert!(outcomes.iter().all(|v| v["duplicate"] == true));
    assert_eq!(lab.messages(), before + 1);
    assert_eq!(lab.notice(report, 1), message);
    let db = lab.db();
    db.execute(
        "UPDATE messages SET route='pushing',notice_at=1 WHERE id=?",
        [&message],
    )
    .unwrap();
    db.execute(
        "UPDATE hiai_task_notices SET phase='coord_pending' WHERE message_id=?",
        [&message],
    )
    .unwrap();
    let repaired = lab.report(&task, "decision");
    assert_eq!(repaired["notifications"][0]["status"], "delivery_unknown");
    let warning = repaired["notification_warning"].as_str().unwrap();
    assert!(warning.contains("不会自动重投") && !warning.contains("-sample"));
    assert_eq!(lab.report(&task, "decision")["notifications"], json!([]));
    assert_eq!(lab.messages(), before + 1);
    assert_eq!(lab.notice(report, 1), message);
}

#[test]
fn coord_notice_reassignment_and_rebinding_make_old_hints_stale() {
    let lab = Lab::new();
    let task = lab.working();
    let report = lab.report(&task, "decision");
    let hint = lab.notice(report["report"]["id"].as_str().unwrap(), 1);
    lab.call(
        OWNER,
        &[
            "task", "handoff", &task, "@other", "--reason", "fixture", "-v", "2", "-k", "offer",
        ],
    );
    let invite = lab.call(OTHER, &["read", &lab.notice(&task, 3)]);
    assert_eq!(
        invite["task_notice"]["context_command"],
        format!("task context {task}")
    );
    let accept = lab.call(OTHER, &["task", "accept", &task, "-v", "3", "-k", "accept"]);
    assert_eq!(accept["context_command"], format!("task context {task}"));
    let stale = lab.call(LEAD, &["read", &hint]);
    assert_eq!(stale["coord_notice"], json!({"status":"stale"}));
    assert!(!stale.to_string().contains("-sample"));

    let version = accept["task"]["version"].to_string();
    let second = lab.call(
        OTHER,
        &[
            "coord",
            "report",
            &task,
            "--kind",
            "blocker",
            "--summary",
            "another-sample",
            "-v",
            &version,
            "-k",
            "post",
        ],
    );
    let old = lab.notice(second["report"]["id"].as_str().unwrap(), 1);
    lab.rebind("lead");
    let after = lab.call(LEAD, &["read", &old]);
    assert_eq!(after["coord_notice"], json!({"status":"stale"}));
    assert!(after.get("reply_command").is_none());
}

#[test]
fn coord_notice_explicit_rollup_is_silent_and_does_not_forward_child_text() {
    let lab = Lab::new();
    let task = lab.working();
    let child = lab.call(
        OWNER,
        &[
            "task",
            "delegate",
            &task,
            "@other",
            "sub",
            "--criteria",
            "done",
            "-v",
            "2",
            "-k",
            "delegate",
        ],
    );
    let sub = child["task"]["id"].as_str().unwrap();
    lab.call(
        OTHER,
        &["task", "start", sub, "-v", "1", "-k", "start-item"],
    );
    let before = lab.messages();
    let posted = lab.call(
        OTHER,
        &[
            "coord",
            "report",
            sub,
            "--kind",
            "progress",
            "--summary",
            "child-sample",
            "-v",
            "2",
            "-k",
            "progress",
        ],
    );
    let report = posted["report"]["id"].as_str().unwrap();
    let result = lab.call(
        OWNER,
        &[
            "coord",
            "rollup",
            &task,
            "--items",
            report,
            "--summary",
            "summary only",
            "-v",
            "3",
            "-k",
            "aggregate",
        ],
    );
    assert_eq!(result["report"]["kind"], "rollup");
    let view = lab.call(LEAD, &["coord", "reports", &task]);
    assert_eq!(view["reports"][0]["summary"], "summary only");
    assert!(!view.to_string().contains("child-sample"));
    assert_eq!(lab.messages(), before);
}
