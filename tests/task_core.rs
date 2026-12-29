//! Public CLI in a synthetic profile. The writer owns its task, so no
//! native notification, service, model, global hook or installer is needed.
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
use uuid::Uuid;

#[test]
fn durable_self_assignment_requires_independent_review_and_cannot_cross_grants() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = dir.path().join("project");
    let home = dir.path().join("profile");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(home.join(".hiai-user/projects")).unwrap();
    let id = Uuid::new_v4();
    let command = |role: bool, args: &[&str], body: Option<Value>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
        c.env_clear().current_dir(&root).args(args);
        for k in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        for k in [
            "USERPROFILE",
            "HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            c.env(k, &home);
        }
        c.env("CODEX_HOME", home.join("codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("missing/codex.exe"));
        if role {
            c.env("CODEX_THREAD_ID", id.to_string());
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(json) = body {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(json.to_string().as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    };
    let call = |args: &[&str], body: Option<Value>| {
        let out = command(false, args, body);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    call(&["init"], None);
    let enroll = || {
        let grant = Uuid::new_v4().to_string();
        fs::write(
            home.join(".hiai-user/projects")
                .join(format!("{grant}.json")),
            json!({"schema":1,"root":root.canonicalize().unwrap(),"id":grant}).to_string(),
        )
        .unwrap();
        fs::write(root.join(".hiai/global-id"), grant).unwrap();
    };
    enroll();
    fs::write(root.join("team.toml"),"version=1\n[team]\nname='demo'\n[[members]]\nrole='writer'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n").unwrap();
    call(
        &["hook", "codex"],
        Some(json!({"session_id":id,"turn_id":"fixture","hook_event_name":"UserPromptSubmit"})),
    );
    call(&["team", "bind", "writer", &format!("codex:{id}")], None);
    call(&["team", "up"], None);
    let apply = |body: Value| {
        let out = command(true, &["task", "apply", "-"], Some(body));
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let create = json!({"op":"create","to":"@writer","key":"create","title":"t","criteria":"ok"});
    let result = apply(create.clone());
    assert_eq!(result["actor"], "writer");
    assert_eq!(result["task"]["reviewer"], "operator");
    assert!(result.get("notice_ids").is_none());
    assert_eq!(apply(create)["duplicate"], true);
    let task = &result["task"]["id"];
    let start = json!({"op":"start","key":"start","id":task,"version":1});
    assert!(
        !command(false, &["task", "apply", "-"], Some(start.clone()))
            .status
            .success()
    );
    assert_eq!(apply(start)["task"]["state"], "working");
    let review = apply(json!({"op":"submit","key":"submit","id":task,"version":2,"result":"ok"}));
    assert_eq!(review["task"]["state"], "review");
    let approve = json!({"op":"approve","key":"review","id":task,"version":3});
    assert!(
        !command(true, &["task", "apply", "-"], Some(approve))
            .status
            .success()
    );
    let details = call(&["task", "show", task.as_str().unwrap()], None);
    assert_eq!(details["events"].as_array().unwrap().len(), 3);
    assert!(!details.to_string().contains(&id.to_string()));
    assert!(
        details["task"]["allowed"]
            .as_array()
            .unwrap()
            .contains(&json!("approve"))
    );
    let db = Connection::open_with_flags(
        root.join(".hiai/mail.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    call(&["detach"], None);
    assert!(!command(false, &["task", "list"], None).status.success());
    enroll();
    assert_eq!(call(&["task", "list"], None)["tasks"], json!([]));
    assert!(
        !command(false, &["task", "show", task.as_str().unwrap()], None)
            .status
            .success()
    );
}
