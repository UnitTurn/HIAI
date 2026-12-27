//! This module is absent in release builds. The CLI parser, hook, mailbox,
//! parent-process walk and message operations all run without a model or service.
use super::*;
use crate::identity::Host;
use std::process::Command;
use tempfile::tempdir;

const A: &str = "ab000000-eeee-4bbb-bbbb-000000000001";
const C: &str = "cd000000-eeee-4ccc-bbbb-000000000002";

#[test]
fn native_mixed_inbox() -> Result<()> {
    // Run in a separate process. No mutation of cargo's environment, and no
    // production option for substituting the trusted parent executable.
    if env::var_os("HIAI_TEST_RECEIPT_CHILD").is_none() {
        let isolated = tempdir()?;
        let out = Command::new(env::current_exe()?)
            .current_dir(isolated.path())
            .args([
                "--exact",
                "cli::receipt_tests::native_mixed_inbox",
                "--nocapture",
            ])
            .env("HIAI_TEST_RECEIPT_CHILD", "1")
            .env("USERPROFILE", isolated.path())
            .env("HOME", isolated.path())
            .env("ANTIGRAVITY_CONVERSATION_ID", A)
            .env("CODEX_THREAD_ID", C)
            .env("CODEX_SESSION_ID", C)
            .env_remove("AGY_CONVERSATION_ID")
            .env_remove("ANTIGRAVITY_PARENT_CONVERSATION_ID")
            .env_remove("HIAI_MANAGED_SESSION")
            .env_remove("HIAI_DESKTOP_CREATOR")
            .output()?;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return Ok(());
    }
    let temp = tempdir()?;
    let root = temp.path().join("模拟协作 1");
    std::fs::create_dir(&root)?;
    let mut db = Store::open(&root)?;
    let agy = Peer::new(Host::Agy, A)?;
    let codex = Peer::new(Host::Codex, C)?;
    let address = agy.to_string();
    let receiver = |args: &[&str]| {
        let args = [
            "hiai",
            "--project",
            root.to_str().unwrap(),
            "--as",
            &address,
        ]
        .into_iter()
        .chain(args.iter().copied());
        run_checked(Cli::try_parse_from(args)?, crate::agy_origin::test_parent)
    };
    let hook = |db: &mut Store, kind: &str| {
        let payload = json!({"hookEventName":kind,"conversationId":A,"rootConversationId":A});
        hook::run(
            db,
            Host::Agy,
            payload.to_string().as_bytes(),
            false,
            0,
            None,
        )
    };
    let mail = |db: &mut Store| -> Result<String> {
        let (msg, _) = db.record(Outgoing {
            from: codex,
            to: agy,
            body: "synthetic message",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        Ok(msg.id)
    };
    db.register(codex, "active", "hook")?;
    hook(&mut db, "SessionStart")?;
    let first = mail(&mut db)?;
    let second = mail(&mut db)?;
    assert!(receiver(&["read", &first]).is_err());
    let hint = hook(&mut db, "PreInvocation")?.to_string();
    assert!(hint.contains(&first) && hint.contains(&second) && hint.contains("inbox"));
    assert!(identity::detect(None).is_err());
    assert!(crate::agy_origin::test_parent());
    let stamp = || {
        db.conn.query_row(
            "SELECT touched FROM peers WHERE address=?",
            [&address],
            |r| r.get::<_, i64>(0),
        )
    };
    let before = stamp()?;
    db.conn
        .execute("UPDATE peers SET touched=0 WHERE address=?", [&address])?;
    assert!(receiver(&["read", &first]).is_err());
    db.conn.execute(
        "UPDATE peers SET touched=?,source='cli' WHERE address=?",
        rusqlite::params![before, address],
    )?;
    assert!(receiver(&["read", &first]).is_err());
    db.conn
        .execute("UPDATE peers SET source='hook' WHERE address=?", [&address])?;
    assert!(receiver(&["send", "codex", "no", "--no-push"]).is_err());
    assert!(receiver(&["inbox", "--all"]).is_err());
    let pending = receiver(&["inbox", "--peek"])?;
    assert_eq!(pending["messages"].as_array().unwrap().len(), 2);
    assert!(db.get(agy, &first)?.read_ms.is_none());
    let message = receiver(&["read", &first])?;
    assert_eq!(message["acknowledged"], true);
    assert!(
        message["reply_command"]
            .as_str()
            .unwrap()
            .contains(&format!("--as {address} reply {first}"))
    );
    let answer = receiver(&["reply", &first, "ack", "--no-push"])?;
    assert_eq!(answer["sender"], address);
    assert_eq!(answer["to"], codex.to_string());
    let id = answer["id"].as_str().unwrap();
    assert!(receiver(&["read", id]).is_err());
    assert!(receiver(&["reply", id, "wrong", "--no-push"]).is_err());
    let remaining = receiver(&["inbox"])?;
    assert_eq!(remaining["messages"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["messages"][0]["id"], second);
    assert_eq!(stamp()?, before);
    assert_eq!(db.get(codex, id)?.body, "ack");
    assert!(db.get(codex, id)?.read_ms.is_none());
    let late = mail(&mut db)?;
    hook(&mut db, "Stop")?;
    assert!(receiver(&["read", &late]).is_err());
    assert!(db.get(agy, &late)?.read_ms.is_none());
    Ok(())
}
