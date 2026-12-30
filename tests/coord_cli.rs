mod coord_support;
use coord_support::{LEAD, Lab, OTHER, OWNER};
use serde_json::{Value, json};
use std::{
    thread,
    time::{Duration, Instant},
};

fn note(key: &str) -> Value {
    json!({"op":"remember","scope":"project","title":"联调","text":"检查 🌿 编码","source":"合成输入","key":key})
}

#[test]
fn coord_cli_memory_history_context_and_identity_boundaries() {
    let lab = Lab::new();
    let task = lab.working();
    let forged = format!("codex:{}", lab.ids[0]);
    for who in [None, OWNER] {
        let out = lab
            .command(who)
            .args(["--as", &forged, "memory", "list"])
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
    let ambiguous = lab
        .command(OWNER)
        .env("CODEX_SESSION_ID", &lab.ids[0])
        .args(["coord", "events"])
        .output()
        .unwrap();
    assert!(!ambiguous.status.success());
    for bad in [
        json!({"op":"memories","wait":0}),
        json!({"op":"events","wait":-1}),
        json!({"op":"events","actor":"lead"}),
        json!({"op":"events","wait":3601}),
    ] {
        assert!(
            !lab.pipe(OWNER, &["coord", "apply", "-"], bad)
                .status
                .success()
        );
    }
    let created = Lab::decode(lab.pipe(OWNER, &["memory", "apply", "-"], note("remember")));
    let id = created["memory"]["id"].as_str().unwrap();
    assert_eq!(created["actor"], "worker");
    let list = lab.call(
        LEAD,
        &["memory", "list", "--scope", "project", "--query", "🌿"],
    );
    assert_eq!(list["memories"][0]["id"], id);
    let rev = json!({"op":"revise","id":id,"version":1,"title":"复核","text":"修正 🌿","source":"合成输入","key":"revise"});
    assert!(
        !lab.pipe(OTHER, &["memory", "apply", "-"], rev.clone())
            .status
            .success()
    );
    assert_eq!(
        Lab::decode(lab.pipe(OWNER, &["coord", "apply", "-"], rev))["memory"]["version"],
        2
    );
    let ctx = lab.call(
        OWNER,
        &["task", "context", &task, "--budget", "80", "--after", "0"],
    );
    assert_eq!(ctx["task"]["id"], task);
    assert!(!ctx["sections"].as_array().unwrap().is_empty());
    assert!(ctx["used"].as_u64().unwrap() <= 80);
    assert!(
        !lab.command(OTHER)
            .args(["task", "context", &task])
            .output()
            .unwrap()
            .status
            .success()
    );
    let revoked = json!({"op":"revoke","id":id,"version":2,"reason":"清理","key":"revoke"});
    Lab::decode(lab.pipe(OWNER, &["memory", "apply", "-"], revoked));
    let chain = lab.call(OWNER, &["memory", "history", id]);
    assert_eq!(chain["memories"].as_array().unwrap().len(), 3);
    assert!(!chain.to_string().contains("🌿"));
    assert!(!chain.to_string().contains("合成输入"));

    let elsewhere = Lab::new();
    assert!(
        !elsewhere
            .command(OWNER)
            .env("CODEX_THREAD_ID", &lab.ids[1])
            .args(["memory", "history", id])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn coord_cli_wait_wakes_only_on_visible_events_and_resumes_after_disconnect() {
    let lab = Lab::new();
    let write = |v| Lab::decode(lab.pipe(OWNER, &["memory", "apply", "-"], v));
    let started = Instant::now();
    let mut wait = lab
        .command(LEAD)
        .args(["coord", "events", "--after", "0", "--wait", "15"])
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(350));
    write(
        json!({"op":"remember","key":"hidden","scope":"role","role":"@worker","title":"私有","text":"仅本人","source":"合成输入"}),
    );
    assert!(wait.try_wait().unwrap().is_none());
    let published = write(note("first"));
    let page = Lab::decode(wait.wait_with_output().unwrap());
    // A read at the timeout boundary could also see the written record.
    // Distinguish that fallback from a real signal-driven wake-up.
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "missed team.pulse"
    );
    assert_eq!(page["timed_out"], false);
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["id"], published["memory"]["id"]);
    assert!(!page.to_string().contains("🌿"));
    let cursor = page["next_after"].to_string();
    let mut disconnected = lab
        .command(LEAD)
        .args(["coord", "events", "--after", &cursor, "--wait", "8"])
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(250));
    disconnected.kill().unwrap();
    disconnected.wait().unwrap();
    let second = write(note("second"));
    assert_eq!(write(note("second"))["duplicate"], true);
    let third = write(note("third"));
    let resumed = lab.call(
        LEAD,
        &[
            "coord", "events", "--after", &cursor, "--wait", "5", "--limit", "1",
        ],
    );
    assert_eq!(resumed["events"][0]["id"], second["memory"]["id"]);
    assert_eq!(resumed["has_more"], true);
    let last = lab.call(
        LEAD,
        &[
            "coord",
            "events",
            "--after",
            &resumed["next_after"].to_string(),
        ],
    );
    assert_eq!(last["events"].as_array().unwrap().len(), 1);
    assert_eq!(last["events"][0]["id"], third["memory"]["id"]);
    let empty = Lab::decode(lab.pipe(
        LEAD,
        &["coord", "apply", "-"],
        json!({"op":"events","after":last["next_after"],"wait":1}),
    ));
    assert_eq!(empty["timed_out"], true);
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["next_after"], last["next_after"]);
}

#[test]
fn coord_cli_wait_does_not_cross_a_role_generation_change() {
    let lab = Lab::new();
    let started = Instant::now();
    let mut wait = lab
        .command(OWNER)
        .args(["coord", "events", "--wait", "15"])
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(650));
    assert!(wait.try_wait().unwrap().is_none());
    lab.rebind("worker");
    let out = wait.wait_with_output().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "missed binding change"
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn coord_cli_wait_fails_closed_on_project_revocation_without_a_team_event() {
    let lab = Lab::new();
    let id = std::fs::read_to_string(lab.root.join(".hiai/global-id")).unwrap();
    let grant = lab
        .home
        .join(".hiai-user/projects")
        .join(format!("{}.json", uuid::Uuid::parse_str(&id).unwrap()));
    assert!(grant.is_file());
    let started = Instant::now();
    let mut wait = lab
        .command(OWNER)
        .args(["coord", "events", "--wait", "15"])
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(650));
    assert!(wait.try_wait().unwrap().is_none());
    std::fs::rename(&grant, grant.with_extension("revoked")).unwrap();
    let out = wait.wait_with_output().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "missed grant revocation"
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}
