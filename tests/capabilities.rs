//! Global-state-free CLI test. The home, enrollment, hook and team are
//! synthetic. No notification, service, installer or provider is used.
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
use uuid::Uuid;

#[test]
fn cli_card_preview_and_override_preserve_the_published_team() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let home = dir.path().join("profile");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(home.join(".hiai-user/projects")).unwrap();
    let id = Uuid::new_v4();
    let address = format!("codex:{id}");
    let launch = |role: bool, args: &[&str], data: Option<Value>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
        cmd.env_clear().current_dir(&root).args(args);
        for k in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        for k in [
            "USERPROFILE",
            "HOME",
            "TMP",
            "TEMP",
            "TMPDIR",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            cmd.env(k, &home);
        }
        cmd.env("CODEX_HOME", home.join("codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH", home.join("missing/codex.exe"));
        if role {
            cmd.env("CODEX_THREAD_ID", id.to_string());
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(v) = data {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(v.to_string().as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    };
    let call = |role: bool, args: &[&str], data: Option<Value>| {
        let out = launch(role, args, data);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    call(false, &["init"], None);
    let grant = Uuid::new_v4().to_string();
    fs::write(
        home.join(".hiai-user/projects")
            .join(format!("{grant}.json")),
        json!({"schema":1,"root":root.canonicalize().unwrap(),"id":grant}).to_string(),
    )
    .unwrap();
    fs::write(root.join(".hiai/global-id"), &grant).unwrap();
    let manifest = "version=1\n[team]\nname='sample'\n[[members]]\nrole='writer'\nharness='codex'\nmode='existing'\ninstructions='unpublished-fixture'\nskills=['Rust','DB']\ncapacity=2\n";
    fs::write(root.join("team.toml"), manifest).unwrap();
    call(
        false,
        &["hook", "codex"],
        Some(json!({"session_id":id,"turn_id":"fixture","hook_event_name":"UserPromptSubmit"})),
    );
    call(false, &["team", "bind", "writer", &address], None);
    let started = call(false, &["team", "up"], None);
    let revision = &started["team"]["revision"];
    assert!(revision.is_string());
    let db = Connection::open_with_flags(
        root.join(".hiai/mail.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let touched = || {
        db.query_row(
            "SELECT touched FROM peers WHERE address=?",
            [&address],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let before = touched();
    let apply = ["capability", "apply", "-"];
    let preview = json!({"op":"pick","skills":[" DB ","rust"]});
    let picked = call(false, &apply, Some(preview.clone()));
    assert_eq!(picked["selected"], json!(["writer"]));
    assert_eq!(picked["members"][0]["skills"], json!(["rust", "db"]));
    assert_eq!(picked["members"][0]["capacity"], 2);
    assert_eq!(call(true, &apply, Some(preview))["selected"], json!([]));
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='hiai_capabilities'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let op = json!({"op":"set","to":"@writer","skills":["SQL"],"capacity":1,
        "version":picked["members"][0]["version"],"available":false,"key":"card","summary":"example"});
    assert!(
        !launch(
            false,
            &["--as", &address, "capability", "apply", "-"],
            Some(op.clone())
        )
        .status
        .success()
    );
    let updated = call(true, &apply, Some(op.clone()));
    assert_eq!(updated["duplicate"], false);
    assert_eq!(updated["members"][0]["status"], "paused");
    assert_eq!(call(true, &apply, Some(op.clone()))["duplicate"], true);
    let mut stale = op;
    stale["key"] = json!("new-request");
    assert!(!launch(true, &apply, Some(stale)).status.success());
    let list = call(false, &["capability", "list"], None);
    assert_eq!(
        list["members"][0]["version"],
        updated["members"][0]["version"]
    );
    assert_eq!(list["members"][0]["skills"], json!(["sql"]));
    for secret in [
        &address[..],
        &grant,
        "unpublished-fixture",
        revision.as_str().unwrap(),
    ] {
        assert!(!list.to_string().contains(secret));
    }
    assert_eq!(
        &call(false, &["team", "status"], None)["revision"],
        revision
    );
    assert_eq!(
        fs::read_to_string(root.join("team.toml")).unwrap(),
        manifest
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(touched(), before);
}
