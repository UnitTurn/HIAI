//! Exercise command wiring against a private enrolled mailbox. The only
//! altered rows are synthetic fixture data in the temporary project.
#[path = "coord_support/mod.rs"]
mod fixture;
use fixture::{LEAD, Lab, OTHER, OWNER};
use serde_json::{Value, json};
use std::{io::Write, process::Stdio};

#[test]
fn cli_boundary_stdin_single_dash_is_data_for_send_and_reply() {
    let lab = Lab::new();
    let dash = |actor, args: &[&str]| {
        let mut cmd = lab.command(actor);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.args(args).stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(b"-").unwrap();
        Lab::decode(child.wait_with_output().unwrap())
    };
    let args = ["send", "@worker", "-", "--key", "literal", "--no-push"];
    let sent = dash(LEAD, &args);
    let again = dash(LEAD, &args);
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["id"], sent["id"]);
    let id = sent["id"].as_str().unwrap();
    let peek = lab.call(OWNER, &["inbox", "--peek"]);
    assert_eq!(peek["messages"][0]["body"], "-");
    assert!(peek["messages"][0]["read_ms"].is_null());
    let response = dash(OWNER, &["reply", id, "-", "--no-push"]);
    let signed = lab.call(LEAD, &["status", id]);
    assert_eq!(signed["reply_id"], response["id"]);
    assert!(signed["read_ms"].is_number());
    assert_eq!(
        lab.call(LEAD, &["read", response["id"].as_str().unwrap()])["body"],
        "-"
    );
}

#[test]
fn cli_boundary_unknown_is_never_a_receipt_and_never_leaks_raw_routes() {
    let lab = Lab::new();
    let send = ["send", "@worker", "fixture", "--key", "once", "--no-push"];
    let id = lab.call(LEAD, &send)["id"].as_str().unwrap().to_owned();
    let set = |route: &str| {
        assert_eq!(
            lab.db()
                .execute("UPDATE messages SET route=? WHERE id=?", [route, &id])
                .unwrap(),
            1
        );
    };
    let failed = |args: &[&str]| {
        let out = lab.command(LEAD).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("opaque-value"));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("opaque-value"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    set("opaque-value\nnot-a-route");
    let status = failed(&["status", &id]);
    assert_eq!(status["route"], "unknown");
    assert!(status["read_ms"].is_null());
    let replay = failed(&send);
    assert_eq!(replay["route"], "unknown");
    assert_eq!(replay["duplicate"], true);
    assert_eq!(replay["id"], id);
    let peek = lab.call(OWNER, &["inbox", "--peek"]);
    assert_eq!(peek["messages"][0]["route"], "unknown");
    assert!(!peek.to_string().contains("opaque-value"));
    let read = lab.call(OWNER, &["read", &id]);
    assert_eq!(read["route"], "unknown");
    assert_eq!(read["acknowledged"], true);
    assert!(read["read_ms"].is_number());
    let receipt = failed(&["status", &id]);
    assert_eq!(receipt["read_ms"], read["read_ms"]);
    let lost = lab.call(LEAD, &["send", "@worker", "lost", "--no-push"]);
    let key = lost["id"].as_str().unwrap();
    lab.db()
        .execute(
            "UPDATE messages SET route='delivery_unknown',notice_at=created WHERE id=?",
            [key],
        )
        .unwrap();
    let read = lab.call(OWNER, &["read", key]);
    assert_eq!(read["route"], "delivery_unknown");
    assert_eq!(read["read_ms"], failed(&["status", key])["read_ms"]);
}

#[test]
fn cli_boundary_context_workflow_and_old_generation_checks_are_shared() {
    let lab = Lab::new();
    let task = lab.working();
    let read = |actor| {
        lab.pipe(
            actor,
            &["coord", "apply", "-"],
            json!({"op":"context","task_id":task,"budget":73}),
        )
    };
    let shortcut = lab.call(OWNER, &["task", "context", &task, "--budget", "73"]);
    assert_eq!(shortcut, Lab::decode(read(OWNER)));
    assert_eq!(shortcut["actor"], "worker");
    assert!(!read(OTHER).status.success());
    let previous = lab.call(LEAD, &["send", "@worker", "old-assignment", "--no-push"]);
    let id = previous["id"].as_str().unwrap();
    lab.rebind("worker");
    for args in [vec!["ack", id], vec!["reply", id, "reject", "--no-push"]] {
        assert!(
            !lab.command(OWNER)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert!(lab.call(LEAD, &["status", id])["read_ms"].is_null());
}
