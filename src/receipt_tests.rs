//! This module is absent in release builds. The CLI parser, hook, mailbox,
//! parent-process walk and message operations all run without a model or service.
use super::{Action, Cli, run_checked};
use crate::{
    global::Profile,
    hook,
    identity::{self, Peer},
    intent::Kind,
    store::{Outgoing, Store},
    transport,
};
use crate::{identity::Host, native_roles, team};
use anyhow::Result;
use clap::Parser;
use serde_json::json;
use std::process::Command;
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::tempdir;
use uuid::Uuid;

const A: &str = "ab000000-eeee-4bbb-bbbb-000000000001";
const C: &str = "cd000000-eeee-4ccc-bbbb-000000000002";
const OTHER: &str = "ab000000-eeee-4bbb-bbbb-000000000003";

// Only a separate instance of this test binary gets a temporary profile,
// synthetic mixed identity and a working directory inside the fixture.
fn isolated(test: &str, case: &str) -> Result<()> {
    let home = tempdir()?;
    let root = home.path().join("模拟协作 1");
    std::fs::create_dir(&root)?;
    let mut child = Command::new(env::current_exe()?);
    child.env_clear();
    for name in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
        if let Some(value) = env::var_os(name) {
            child.env(name, value);
        }
    }
    for name in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "PATH",
    ] {
        child.env(name, home.path());
    }
    child
        .current_dir(root)
        .args(["--exact", test, "--nocapture"])
        .env("HIAI_TEST_RECEIPT_CHILD", case)
        .env("CODEX_HOME", home.path().join("codex"))
        .env(
            "CODEX_APP_RUNTIME_CLI_PATH",
            home.path().join("missing/codex.exe"),
        )
        .env("ANTIGRAVITY_CONVERSATION_ID", A)
        .env("CODEX_THREAD_ID", C)
        .env("CODEX_SESSION_ID", C);
    match case {
        "conflict" => child.env("AGY_CONVERSATION_ID", OTHER),
        "parent" => child.env("ANTIGRAVITY_PARENT_CONVERSATION_ID", OTHER),
        "alias" => child
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env("ANTIGRAVITY_AGENT_ID", A),
        "managed" => child.env("HIAI_MANAGED_SESSION", "1"),
        "valid" => &mut child,
        _ => unreachable!(),
    };
    let out = child.output()?;
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{test} ({case})\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn native_mixed_inbox() -> Result<()> {
    // Run in a separate process. No mutation of cargo's environment, and no
    // production option for substituting the trusted parent executable.
    if env::var_os("HIAI_TEST_RECEIPT_CHILD").is_none() {
        return isolated("cli::receipt_tests::native_mixed_inbox", "valid");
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
    let stamp = |db: &Store| {
        db.conn.query_row(
            "SELECT touched FROM peers WHERE address=?",
            [&address],
            |r| r.get::<_, i64>(0),
        )
    };
    let before = stamp(&db)?;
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
    assert_eq!(stamp(&db)?, before);
    assert_eq!(db.get(codex, id)?.body, "ack");
    assert!(db.get(codex, id)?.read_ms.is_none());
    let direct = mail(&mut db)?;
    assert!(receiver(&["ack", &direct]).is_err());
    assert!(db.get(agy, &direct)?.read_ms.is_none());
    assert!(receiver(&["ack", id]).is_err());
    assert_eq!(stamp(&db)?, before);
    let late = mail(&mut db)?;
    hook(&mut db, "Stop")?;
    assert!(receiver(&["read", &late]).is_err());
    assert!(receiver(&["ack", &late]).is_err());
    assert!(db.get(agy, &late)?.read_ms.is_none());
    Ok(())
}

const ROSTER: &str = r#"
version=1
[team]
name="Mixed fixture"
[[members]]
role="author"
harness="agy"
mode="existing"
instructions="test"
[[members]]
role="lead"
title="负责人"
harness="codex"
mode="existing"
instructions="test"
[[members]]
role="review"
harness="agy"
mode="existing"
instructions="test"
[[members]]
role="terminal"
harness="agy-cli"
mode="existing"
instructions="test"
[[members]]
role="bot"
harness="codex"
mode="managed"
instructions="test"
"#;

fn boundary(db: &mut Store, peer: Peer, event: &str) -> Result<()> {
    let transcript = if peer.host == Host::AgyCli {
        "mock/.gemini/antigravity-cli/conversations/test"
    } else {
        "mock/.gemini/antigravity/brain/test"
    };
    let id = peer.id.to_string();
    let input = json!({
        "hookEventName":event, "conversationId":id, "rootConversationId":id,
        "transcriptPath":transcript, "turnId":"fixture-turn"
    });
    hook::run(db, peer.host, input.to_string().as_bytes(), false, 0, None)?;
    Ok(())
}

fn published(root: &Path) -> Result<Store> {
    let mut db = Store::open(root)?;
    team::write_config(&db.root, None, ROSTER)?;
    for (role, peer) in [
        ("author", Peer::new(Host::Agy, A)?),
        ("lead", Peer::new(Host::Codex, C)?),
        ("review", Peer::new(Host::Agy, OTHER)?),
        (
            "terminal",
            Peer {
                host: Host::AgyCli,
                id: Uuid::new_v4(),
            },
        ),
    ] {
        let event = if peer.host == Host::Codex {
            "UserPromptSubmit"
        } else {
            "PreInvocation"
        };
        boundary(&mut db, peer, event)?;
        native_roles::change(&mut db, role, Some(peer), None)?;
    }
    // The managed peer is a negative control. Answer the test handshake in
    // memory and forbid every launcher that could talk to a desktop.
    team::start_using(
        &db,
        None,
        Duration::from_secs(1),
        false,
        false,
        None,
        team::Launchers {
            send: Some(&|_, host, _, prompt, _| {
                let answer = prompt
                    .lines()
                    .last()
                    .unwrap()
                    .strip_prefix("Required response: ")
                    .unwrap();
                assert!(answer.starts_with("READY bot "));
                Ok((
                    Peer {
                        host,
                        id: Uuid::new_v4(),
                    },
                    answer.into(),
                ))
            }),
            preflight: |_, _| panic!("unexpected host preflight"),
            prepare: |_, _, _| panic!("unexpected project creation"),
            provision: |_, _, _, _| panic!("unexpected session creation"),
        },
    )?;
    Ok(db)
}

#[test]
fn codex_wake_cue_requires_same_registration_and_exact_batch() -> Result<()> {
    if env::var_os("HIAI_TEST_RECEIPT_CHILD").is_none() {
        return isolated(
            "cli::receipt_tests::codex_wake_cue_requires_same_registration_and_exact_batch",
            "valid",
        );
    }
    let mut db = published(&env::current_dir()?)?;
    let profile = Profile::discover()?;
    profile.enroll_project(&db.root)?;
    let peer = Peer::new(Host::Codex, C)?;
    let stage = |db: &mut Store| -> Result<(String, String)> {
        let (m, _) = db.record(Outgoing {
            from: Peer::new(Host::Agy, A)?,
            to: peer,
            body: "wake-private",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        db.conn.execute(
            "UPDATE messages SET route='waking',notice_at=? WHERE id=?",
            rusqlite::params![crate::store::now(), m.id],
        )?;
        let ids = std::slice::from_ref(&m.id);
        let cue = transport::hint(&db.root, peer, ids)?;
        assert!(
            cue.contains("相同 ID") && cue.contains("跳过 read") && !cue.contains("wake-private")
        );
        transport::marker::stage(db, peer, ids, &cue)?;
        db.conn.execute(
            "UPDATE messages SET route='wake_queued' WHERE id=?",
            [&m.id],
        )?;
        Ok((m.id, cue))
    };
    let submit = |db: &mut Store, prompt: &str| -> Result<String> {
        let h = json!({"hook_event_name":"UserPromptSubmit","session_id":C,"turn_id":"wake-fixture","prompt":prompt});
        let v = hook::run(db, Host::Codex, h.to_string().as_bytes(), false, 0, None)?;
        let text = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert!(text.len() <= 7168);
        Ok(text.to_owned())
    };
    let (id, cue) = stage(&mut db)?;
    assert!(!submit(&mut db, "")?.contains("wake-private"));
    assert!(!submit(&mut db, &format!("{cue} extra"))?.contains("wake-private"));
    assert!(submit(&mut db, &cue)?.contains("wake-private"));
    assert!(!submit(&mut db, &cue)?.contains("wake-private"));
    assert!(db.get(peer, &id)?.read_ms.is_none());
    let (seen, read_cue) = stage(&mut db)?;
    db.mark_read(peer, &seen)?;
    assert!(!submit(&mut db, &read_cue)?.contains("wake-private"));
    let (unknown, lost) = stage(&mut db)?;
    db.conn.execute(
        "UPDATE messages SET route='delivery_unknown' WHERE id=?",
        [unknown],
    )?;
    assert!(!submit(&mut db, &lost)?.contains("wake-private"));
    let (_, expired) = stage(&mut db)?;
    db.conn
        .execute("UPDATE hiai_native_cues SET created=0", [])?;
    assert!(!submit(&mut db, &expired)?.contains("wake-private"));
    let (_, retired) = stage(&mut db)?;
    db.conn.execute(
        "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
        [Uuid::new_v4().to_string()],
    )?;
    assert!(!submit(&mut db, &retired)?.contains("wake-private"));
    let (_, revoked) = stage(&mut db)?;
    let grant = profile.registered_id(&db.root).unwrap();
    std::fs::rename(
        profile.grants().join(format!("{grant}.json")),
        profile.grants().join(format!("{grant}.retired")),
    )?;
    assert!(!submit(&mut db, &revoked)?.contains("wake-private"));
    Ok(())
}

#[test]
fn native_mixed_marker_is_bound_one_shot_and_never_an_ack() -> Result<()> {
    if env::var_os("HIAI_TEST_RECEIPT_CHILD").is_none() {
        return isolated(
            "cli::receipt_tests::native_mixed_marker_is_bound_one_shot_and_never_an_ack",
            "valid",
        );
    }
    let mut db = published(&env::current_dir()?)?;
    Profile::discover()?.enroll_project(&db.root)?;
    let agy = Peer::new(Host::Agy, A)?;
    let sender = Peer::new(Host::Codex, C)?;
    let reserve = |db: &mut Store| -> Result<(String, String)> {
        let (m, _) = db.record(Outgoing {
            from: sender,
            to: agy,
            body: "synthetic-only-body",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        assert_eq!(db.plan(&m, agy, false)?, crate::store::Route::Native);
        let ids = std::slice::from_ref(&m.id);
        let cue = crate::direct::reference(db, agy, ids)?;
        assert!(cue.contains(&m.id) && !cue.contains("synthetic-only-body"));
        transport::marker::stage(db, agy, ids, &cue)?;
        db.finish_push(&m.id, "agentapi_accepted")?;
        Ok((m.id, cue))
    };
    let callback = |db: &mut Store, target: &str, prompt: &str| -> Result<String> {
        let event = json!({"hookEventName":"PreInvocation","conversationId":target,"rootConversationId":target,"userPrompt":prompt});
        Ok(hook::run(db, Host::Agy, event.to_string().as_bytes(), false, 0, None)?.to_string())
    };
    let (id, cue) = reserve(&mut db)?;
    assert!(!callback(&mut db, OTHER, &cue)?.contains("synthetic-only-body"));
    assert!(!callback(&mut db, A, &format!("{cue} extra"))?.contains("synthetic-only-body"));
    let packet = callback(&mut db, A, &cue)?;
    assert!(packet.contains("synthetic-only-body") && packet.contains(&id));
    assert!(!callback(&mut db, A, &cue)?.contains("synthetic-only-body"));
    assert!(db.get(agy, &id)?.read_ms.is_none());
    let ack = || {
        run_checked(
            Cli::try_parse_from([
                "hiai",
                "--project",
                db.root.to_str().unwrap(),
                "--as",
                &agy.to_string(),
                "ack",
                &id,
            ])?,
            crate::agy_origin::test_parent,
        )
    };
    let receipt = ack()?;
    assert_eq!(receipt["acknowledged"], true);
    assert_eq!(receipt["duplicate"], false);
    assert!(receipt.get("body").is_none());
    assert_eq!(ack()?["duplicate"], true);
    let plain = |db: &mut Store| -> Result<String> {
        let event =
            json!({"hookEventName":"PreInvocation","conversationId":A,"rootConversationId":A});
        Ok(hook::run(db, Host::Agy, event.to_string().as_bytes(), false, 0, None)?.to_string())
    };
    let (first, _) = reserve(&mut db)?;
    let (second, _) = reserve(&mut db)?;
    db.conn
        .execute("UPDATE messages SET route='pushing' WHERE id=?", [&first])?;
    let early = plain(&mut db)?;
    assert!(
        early.contains(&first) && early.contains("synthetic-only-body") && !early.contains(&second)
    );
    db.finish_push(&first, "agentapi_accepted")?;
    let later = plain(&mut db)?;
    assert!(later.contains(&second) && !later.contains(&first));
    assert!(!plain(&mut db)?.contains("synthetic-only-body"));
    // Only the available slots in this callback can consume the marker.
    let (one, _) = reserve(&mut db)?;
    let (two, _) = reserve(&mut db)?;
    let ids = [one.clone(), two.clone()];
    db.conn.execute(
        "UPDATE messages SET route='pushing' WHERE id IN (?,?)",
        [&one, &two],
    )?;
    let cue = crate::direct::reference(&db, agy, &ids)?;
    transport::marker::stage(&db, agy, &ids, &cue)?;
    for id in &ids {
        db.finish_push(id, "agentapi_accepted")?;
    }
    let raw = br#"{"prompt":null}"#;
    assert!(transport::marker::take(&db, agy, "PreInvocation", raw, 0)?.is_empty());
    assert_eq!(
        transport::marker::take(&db, agy, "PreInvocation", raw, 1)?,
        vec![one]
    );
    let next = plain(&mut db)?;
    assert!(next.contains(&two) && next.contains("synthetic-only-body"));
    assert!(!plain(&mut db)?.contains("synthetic-only-body"));
    let (unknown, _) = reserve(&mut db)?;
    db.conn.execute(
        "UPDATE messages SET route='delivery_unknown' WHERE id=?",
        [&unknown],
    )?;
    assert!(!plain(&mut db)?.contains("synthetic-only-body"));
    let (read, read_cue) = reserve(&mut db)?;
    db.mark_read(agy, &read)?;
    assert!(!callback(&mut db, A, &read_cue)?.contains("synthetic-only-body"));
    let (_, expired) = reserve(&mut db)?;
    db.conn
        .execute("UPDATE hiai_native_cues SET created=0", [])?;
    assert!(!callback(&mut db, A, &expired)?.contains("synthetic-only-body"));
    let (_, old) = reserve(&mut db)?;
    db.conn.execute(
        "UPDATE hiai_native_roles SET token=? WHERE role='author'",
        [Uuid::new_v4().to_string()],
    )?;
    assert!(!callback(&mut db, A, &old)?.contains("synthetic-only-body"));
    assert!(!plain(&mut db)?.contains("synthetic-only-body"));
    Ok(())
}

fn outgoing(root: &Path, action: &str, target: &str) -> Cli {
    let address = format!("agy:{A}");
    let key = format!("test-{action}");
    let mut args = vec![
        "hiai",
        "--project",
        root.to_str().unwrap(),
        "--as",
        &address,
        action,
        target,
        "fixture",
        "--no-push",
        "--key",
        &key,
    ];
    if action == "ask" {
        args.extend(["--timeout", "1"]);
    }
    Cli::try_parse_from(args).unwrap()
}

fn denied_both(root: &Path, target: &str) {
    for action in ["send", "ask"] {
        let mut cmd = outgoing(root, action, target);
        // A prior successful command must not mask a missing guard through
        // a mismatched request key.
        match &mut cmd.cmd {
            Action::Send { msg, .. } | Action::Ask { msg, .. } => msg.key = None,
            _ => unreachable!(),
        }
        assert!(
            run_checked(cmd, crate::agy_origin::test_parent).is_err(),
            "{action} {target} should be denied"
        );
    }
}

fn counts(db: &Store) -> Result<(i64, i64)> {
    Ok(db.conn.query_row(
        "SELECT (SELECT count(*) FROM messages), (SELECT count(*) FROM receivers)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

#[test]
fn mixed_role_proof_must_outlive_deferred_input() -> Result<()> {
    if env::var_os("HIAI_TEST_RECEIPT_CHILD").is_none() {
        return isolated(
            "cli::receipt_tests::mixed_role_proof_must_outlive_deferred_input",
            "valid",
        );
    }
    let root = env::current_dir()?;
    let mut db = published(&root)?;
    Profile::discover()?.enroll_project(&db.root)?;
    let cmd = outgoing(&root, "ask", "@lead");
    let mut actor = super::auth::mailbox(&cmd, &root, crate::agy_origin::test_parent)?;
    let agy = actor.identity.unwrap();
    let msg = || crate::mailbox::Text {
        text: "-".to_owned(),
        kind: Some(Kind::Question),
        no_push: true,
        ..Default::default()
    };
    let no_input = |_| -> Result<String> { panic!("unverified target cannot request input") };
    assert!(
        crate::mailbox::addressed(
            &mut actor.db,
            actor.origin,
            agy,
            "@absent",
            msg(),
            1,
            no_input
        )
        .is_err()
    );
    let mut reads = 0;
    let expired =
        crate::mailbox::addressed(&mut actor.db, actor.origin, agy, "@lead", msg(), 1, |_| {
            reads += 1;
            db.conn.execute(
                "UPDATE peers SET touched=0 WHERE address=?",
                [agy.to_string()],
            )?;
            Ok("after-expiry".to_owned())
        });
    assert_eq!(reads, 1);
    assert!(expired.is_err());
    assert_eq!(counts(&db)?, (0, 0));
    assert!(
        super::auth::recheck_input(&db.root, actor.origin, crate::agy_origin::test_parent).is_err()
    );
    boundary(&mut db, agy, "PreInvocation")?;
    assert!(super::auth::recheck_input(&db.root, actor.origin, || false).is_err());
    super::auth::recheck_input(&db.root, actor.origin, crate::agy_origin::test_parent)?;
    Ok(())
}

#[test]
fn native_mixed_role_send_and_ask() -> Result<()> {
    let Ok(case) = env::var("HIAI_TEST_RECEIPT_CHILD") else {
        for case in ["valid", "conflict", "parent", "alias", "managed"] {
            isolated("cli::receipt_tests::native_mixed_role_send_and_ask", case)?;
        }
        return Ok(());
    };
    let verified = crate::agy_origin::test_parent;
    assert!(verified());
    let root = env::current_dir()?;
    assert_eq!(root.file_name().unwrap(), "模拟协作 1");
    assert_eq!(
        root.parent().unwrap().canonicalize()?,
        Path::new(&env::var_os("USERPROFILE").unwrap()).canonicalize()?
    );
    let agy = Peer::new(Host::Agy, A)?;
    let lead = Peer::new(Host::Codex, C)?;
    let review = Peer::new(Host::Agy, OTHER)?;
    let mut db = published(&root)?;
    let profile = Profile::discover()?;
    assert!(db.active_agy_hook(agy)?);
    assert_eq!(identity::origin()?, identity::Origin::Mixed { agy });
    if case == "valid" {
        denied_both(&root, "@lead");
    }
    assert!(profile.enroll_project(&db.root)?);
    assert_eq!(team::lookup(&db, "@lead")?, lead);
    if case != "valid" {
        denied_both(&root, "@lead");
        assert_eq!(counts(&db)?, (0, 0));
        return Ok(());
    }
    assert_eq!(db.verified_role(agy, "@lead")?, lead);
    // Every other prerequisite is valid, including the desktop parent.
    for action in ["send", "ask"] {
        let cmd = || outgoing(&root, action, "@lead");
        assert!(run_checked(cmd(), || false).is_err());
        for project in [None, Some(PathBuf::from("."))] {
            let mut args = cmd();
            args.project = project;
            assert!(run_checked(args, verified).is_err());
        }
        for who in [
            None,
            Some(lead),
            Some(review),
            Some(Peer::new(Host::AgyCli, A)?),
        ] {
            let mut args = cmd();
            args.as_peer = who;
            assert!(run_checked(args, verified).is_err());
        }
    }
    // Both projects are valid and contain the same native identities. Only
    // one is the current working directory's project.
    let sibling = tempdir()?;
    let other = published(sibling.path())?;
    assert!(profile.enroll_project(&other.root)?);
    denied_both(sibling.path(), "@lead");
    assert_eq!(counts(&other)?, (0, 0));
    assert_eq!(team::lookup(&db, "@负责人")?, lead);
    assert!(team::managed(&db, team::lookup(&db, "@bot")?)?);
    for name in [
        "codex",
        "agy",
        &lead.to_string(),
        &review.to_string(),
        "lead",
        "@LEAD",
        "@ｌｅａｄ",
        "@负责人",
        "@author",
        "@bot",
        "@terminal",
        "@absent",
    ] {
        assert!(db.verified_role(agy, name).is_err(), "{name}");
        denied_both(&root, name);
    }
    assert_eq!(counts(&db)?, (0, 0));

    // Use an old but still valid timestamp so even very fast writes cannot
    // accidentally pass the non-refresh assertion within the same millisecond.
    let stamp = crate::store::now() - 60_000;
    db.conn.execute(
        "UPDATE peers SET touched=? WHERE address=?",
        rusqlite::params![stamp, agy.to_string()],
    )?;
    let send = || outgoing(&root, "send", "@lead");
    let first = run_checked(send(), verified)?;
    assert_eq!(first["sender"], agy.to_string());
    assert_eq!(first["to"], lead.to_string());
    assert_eq!(first["duplicate"], false);
    let repeat = run_checked(send(), verified)?;
    assert_eq!(repeat["id"], first["id"]);
    assert_eq!(repeat["duplicate"], true);
    let ask = run_checked(outgoing(&root, "ask", "@review"), verified)?;
    assert_eq!(ask["to"], review.to_string());
    assert_eq!(ask["sender"], agy.to_string());
    assert_eq!(ask["kind"], "question");
    assert_eq!(ask["state"], "timeout");
    assert_eq!(ask["request_id"], ask["id"]);
    assert_eq!(counts(&db)?, (2, 0));
    let touched: i64 = db.conn.query_row(
        "SELECT touched FROM peers WHERE address=? AND source='hook' AND lifecycle='active'",
        [agy.to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(touched, stamp);

    invalidated_proofs(&mut db, agy, lead, review)?;
    assert_eq!(counts(&db)?, (2, 0));
    Ok(())
}

// Revalidate at the storage boundary too. The role, enrollment or hook can
// change between destination resolution and the actual SQLite write.
fn invalidated_proofs(db: &mut Store, agy: Peer, lead: Peer, review: Peer) -> Result<()> {
    let root = db.root.clone();
    let write = |db: &mut Store, key: Option<&str>| {
        db.record_verified(
            Outgoing {
                from: agy,
                to: lead,
                body: "fixture",
                parent: None,
                request_key: key,
                wait: Duration::ZERO,
                lease: None,
                resume: None,
            },
            Kind::Task,
            false,
            "@lead",
        )
    };
    assert_eq!(db.verified_role(agy, "@lead")?, lead);
    db.conn.execute(
        "UPDATE peers SET touched=? WHERE address=?",
        rusqlite::params![crate::store::now() - 31 * 60_000, agy.to_string()],
    )?;
    denied_both(&root, "@lead");
    assert!(write(db, Some("test-send")).is_err());
    db.conn.execute(
        "UPDATE peers SET touched=?,source='cli' WHERE address=?",
        rusqlite::params![crate::store::now(), agy.to_string()],
    )?;
    denied_both(&root, "@lead");
    boundary(db, agy, "Stop")?;
    denied_both(&root, "@lead");
    boundary(db, agy, "PreInvocation")?;
    assert_eq!(db.verified_role(agy, "@review")?, review);
    boundary(db, review, "SessionEnd")?;
    denied_both(&root, "@review");
    boundary(db, review, "PreInvocation")?;

    let replacement = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    boundary(db, replacement, "PreInvocation")?;
    native_roles::change(db, "author", Some(replacement), None)?;
    assert!(db.active_agy_hook(agy)?);
    assert_eq!(team::lookup(db, "@author")?, replacement);
    denied_both(&root, "@lead");
    native_roles::change(db, "author", Some(agy), None)?;
    assert_eq!(db.verified_role(agy, "@lead")?, lead);

    let changed = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    boundary(db, changed, "UserPromptSubmit")?;
    native_roles::change(db, "lead", Some(changed), None)?;
    assert_eq!(db.verified_role(agy, "@lead")?, changed);
    assert!(write(db, None).is_err());
    assert!(write(db, Some("test-send")).is_err());
    native_roles::change(db, "lead", Some(lead), None)?;

    let profile = Profile::discover()?;
    assert_eq!(db.verified_role(agy, "@lead")?, lead);
    assert_eq!(profile.detach(&root)?["revoked"], true);
    denied_both(&root, "@lead");
    assert!(write(db, None).is_err());
    assert!(profile.enroll_project(&root)?);
    assert_eq!(db.verified_role(agy, "@lead")?, lead);
    team::stop(db)?;
    denied_both(&root, "@lead");
    assert!(write(db, None).is_err());
    Ok(())
}
