use super::child::submit_with_guard;
use super::*;
use crate::store::Message;
use crate::store::Outgoing;
use serde_json::json;
use std::{
    io,
    process::Command,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

const TARGET: &str = "ab123456-2345-4321-8456-123456789abc";
const OTHER: &str = "cd654321-5432-4123-8234-123456789abc";

fn reserved() -> Result<(TempDir, Store, Message, Peer)> {
    let dir = tempdir()?;
    let mut db = Store::open(dir.path())?;
    let from = Peer::new(Host::Codex, OTHER)?;
    let to = Peer::new(Host::Agy, TARGET)?;
    db.register(from, "present", "test")?;
    db.register(to, "present", "test")?;
    let (m, _) = db.record(Outgoing {
        from,
        to,
        body: "synthetic-payload-不进命令",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    assert_eq!(db.plan(&m, to, false)?, Route::Native);
    Ok((dir, db, m, to))
}

#[test]
fn host_plans_preserve_offline_and_local_only_routes() -> Result<()> {
    let dir = tempdir()?;
    let mut db = Store::open(dir.path())?;
    let tx = db.conn.transaction()?;
    for (host, state, expected) in [
        (Host::Agy, "present", Route::Native),
        (Host::Agy, "ended", Route::Local("stored_offline")),
        (Host::AgyCli, "active", Route::Local("hook_pending")),
        (Host::Operator, "present", Route::Local("operator_inbox")),
    ] {
        let to = Peer {
            host,
            id: uuid::Uuid::new_v4(),
        };
        let observed = observe(&db.root, &tx, to)?;
        assert_eq!(observed, Observation::Unchanged);
        assert_eq!(plan(&db.root, &tx, to, OTHER, state, observed)?, expected);
    }
    let codex = Peer::new(Host::Codex, TARGET)?;
    assert_eq!(
        plan(&db.root, &tx, codex, OTHER, "idle", Observation::Invalid)?,
        Route::Local("stored_offline")
    );
    Ok(())
}

#[test]
fn ordinary_reservation_cannot_authorize_a_formal_notice() -> Result<()> {
    let (_dir, db, m, to) = reserved()?;
    let mut prepared = false;
    let outcome = send_reference(
        &db,
        &[m.id],
        to,
        Origin::Notice,
        false,
        antigravity::API,
        |cue| {
            assert!(!cue.contains(&m.body));
            prepared = true;
            // An accidental launch would be Unknown rather than NotSent.
            let mut child = Command::new(std::env::current_exe()?);
            child.arg("--hiai-invalid-test-option");
            Ok(child)
        },
    );
    assert!(prepared && matches!(outcome, NativeOutcome::NotSent(_)));
    Ok(())
}

#[test]
fn only_failures_before_the_write_process_starts_are_not_sent() -> Result<()> {
    let (dir, db, _, to) = reserved()?;
    // An invalid notice fails locally before any Desktop lookup.
    assert!(matches!(
        submit(&db, &["invalid-id".to_owned()], to, Origin::Mailbox),
        NativeOutcome::NotSent(_)
    ));
    let missing = Command::new(dir.path().join("missing.exe"));
    assert!(matches!(
        submit_with_guard(to, missing, antigravity::API, || Ok(((), None))),
        NativeOutcome::NotSent(_)
    ));

    // Only run this test binary. libtest rejects the option before running tests.
    let mut rejected = Command::new(std::env::current_exe()?);
    rejected.arg("--hiai-invalid-test-option");
    assert!(matches!(
        submit_with_guard(to, rejected, antigravity::API,||Ok(((),None))),
        NativeOutcome::Unknown(reason) if reason.contains("退出码")
    ));
    for error in [io::ErrorKind::TimedOut, io::ErrorKind::BrokenPipe] {
        assert!(matches!(
            antigravity::API.classify(to, Err(io::Error::from(error).into())),
            NativeOutcome::Unknown(_)
        ));
    }
    Ok(())
}

#[test]
fn acceptance_requires_a_receipt_for_this_target() -> Result<()> {
    let codex = Peer::new(Host::Codex, TARGET)?;
    let agy = Peer::new(Host::Agy, TARGET)?;
    let queue = |id, thread| format!("Queued message {id} for thread {thread}.\r\n").into_bytes();
    assert_eq!(
        codex::QUEUE.classify(codex, Ok(queue(OTHER, TARGET))),
        NativeOutcome::Accepted("codex_queued")
    );
    for bytes in [queue("invalid", TARGET), queue(OTHER, OTHER), vec![]] {
        assert!(matches!(
            codex::QUEUE.classify(codex, Ok(bytes)),
            NativeOutcome::Unknown(_)
        ));
    }
    let receipt = json!({"sendMessage":{"recipientId":TARGET}});
    assert_eq!(
        antigravity::API.classify(agy, Ok(serde_json::to_vec(&json!({"response":receipt}))?)),
        NativeOutcome::Accepted("agentapi_accepted")
    );
    for bytes in [
        vec![],
        b"private_output".to_vec(),
        b"{}".to_vec(),
        serde_json::to_vec(&json!({"response":{"sendMessage":{"recipientId":OTHER}}}))?,
        serde_json::to_vec(&json!({"response":receipt,"error":"private_output"}))?,
        serde_json::to_vec(&json!({"response":receipt,"success":false}))?,
        serde_json::to_vec(
            &json!({"response":{"sendMessage":{"recipientId":TARGET,"error":"private_output"}}}),
        )?,
    ] {
        assert!(matches!(
            antigravity::API.classify(agy, Ok(bytes)),
            NativeOutcome::Unknown(reason) if !reason.contains("private_output")
        ));
    }
    Ok(())
}

#[test]
fn task_guard_drops_before_receipt_and_denial_never_spawns() -> Result<()> {
    const KEY: &str = "HIAI_TEST_TASK_ADMIT_CHILD";
    if let Some(dir) = std::env::var_os(KEY) {
        let root = Path::new(&dir);
        let start = Instant::now();
        loop {
            if let Ok(_lock) = crate::global::enrollment_lock(root) {
                std::fs::write(root.join("available"), b"ok")?;
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(3),
                "enrollment locked while waiting for receipt"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    std::fs::create_dir(root.join(".hiai"))?;
    let to = Peer {
        host: Host::Codex,
        id: uuid::Uuid::new_v4(),
    };
    let fixture = || -> Result<Command> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.env_clear().current_dir(root);
        for name in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(v) = std::env::var_os(name) {
                cmd.env(name, v);
            }
        }
        cmd.args([
            "--exact",
            "transport::native_tests::task_guard_drops_before_receipt_and_denial_never_spawns",
        ])
        .env(KEY, root);
        Ok(cmd)
    };
    let denied = submit_with_guard(to, fixture()?, codex::QUEUE, || {
        Err::<((), Option<rusqlite::Transaction<'_>>), _>(anyhow::anyhow!("expired"))
    });
    assert!(matches!(denied, NativeOutcome::NotSent(_)) && !root.join("available").exists());
    // The test child can only produce its marker if another task writer can
    // acquire the same project lock while the parent is still awaiting I/O.
    let out = submit_with_guard(to, fixture()?, codex::QUEUE, || {
        Ok((crate::global::enrollment_lock(root)?, None))
    });
    assert!(matches!(out, NativeOutcome::Unknown(_)));
    assert!(root.join("available").is_file());
    Ok(())
}
