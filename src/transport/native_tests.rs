use super::*;
use crate::store::Outgoing;
use serde_json::json;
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
        body: "fixture",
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
fn only_failures_before_the_write_process_starts_are_not_sent() -> Result<()> {
    let (dir, db, _, to) = reserved()?;
    // An invalid notice fails locally before any Desktop lookup.
    assert!(matches!(
        attempt_native(&db, "invalid-id", to),
        NativeOutcome::NotSent(_)
    ));
    let missing = Command::new(dir.path().join("missing.exe"));
    assert!(matches!(
        submit_native(to, missing, "fixture"),
        NativeOutcome::NotSent(_)
    ));

    // Only run this test binary. libtest rejects the option before running tests.
    let mut rejected = Command::new(std::env::current_exe()?);
    rejected.arg("--hiai-invalid-test-option");
    assert!(matches!(
        submit_native(to, rejected, "fixture"),
        NativeOutcome::Unknown(reason) if reason.contains("退出码")
    ));
    for error in [io::ErrorKind::TimedOut, io::ErrorKind::BrokenPipe] {
        assert!(matches!(
            native_receipt(to, Err(io::Error::from(error).into())),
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
        native_receipt(codex, Ok(queue(OTHER, TARGET))),
        NativeOutcome::Accepted("codex_queued")
    );
    for bytes in [queue("invalid", TARGET), queue(OTHER, OTHER), vec![]] {
        assert!(matches!(
            native_receipt(codex, Ok(bytes)),
            NativeOutcome::Unknown(_)
        ));
    }
    let receipt = json!({"sendMessage":{"recipientId":TARGET}});
    assert_eq!(
        native_receipt(agy, Ok(serde_json::to_vec(&json!({"response":receipt}))?)),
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
            native_receipt(agy, Ok(bytes)),
            NativeOutcome::Unknown(reason) if !reason.contains("private_output")
        ));
    }
    Ok(())
}

#[test]
fn accepted_or_uncertain_notices_cannot_be_enqueued_or_claimed_again() -> Result<()> {
    for (outcome, expected) in [
        (
            NativeOutcome::Accepted("agentapi_accepted"),
            "agentapi_accepted",
        ),
        (
            NativeOutcome::Unknown("disconnected".into()),
            "delivery_unknown",
        ),
    ] {
        let (_dir, mut db, m, to) = reserved()?;
        let (route, warning) = finish_native(&db, &m.id, outcome, |_| panic!("duplicate"))?;
        assert_eq!(route, expected);
        assert_eq!(warning.is_some(), expected == "delivery_unknown");
        assert_eq!(db.plan(&m, to, false)?, Route::Local(expected));
        assert!(db.claim(to, None, true)?.unwrap().is_empty());
    }
    Ok(())
}

#[test]
fn not_sent_hands_off_while_pushing_or_releases_the_original_notice() -> Result<()> {
    for registration in [Ok(true), Ok(false), Err(anyhow::anyhow!("offline"))] {
        let (_dir, mut db, m, to) = reserved()?;
        let pending = matches!(registration, Ok(true));
        let mut called = false;
        let outcome = NativeOutcome::NotSent("host unavailable".into());
        let (route, warning) = finish_native(&db, &m.id, outcome, |db| {
            called = true;
            assert_eq!(db.get(to, &m.id)?.route, "pushing");
            if pending {
                // Fake only the successful state transition. Never start a worker.
                db.conn.execute(
                    "UPDATE messages SET route='retry_pending',notice_at=NULL WHERE id=?",
                    [&m.id],
                )?;
            }
            registration
        })?;
        assert!(called && warning.is_some());
        assert_eq!(
            route,
            if pending {
                "retry_pending"
            } else {
                "push_failed"
            }
        );
        let original = db.get(to, &m.id)?;
        assert_eq!(original.route, route);
        assert_eq!(original.body, m.body);
        if !pending {
            assert!(original.noticed_ms.is_none());
            assert_eq!(db.claim(to, None, true)?.unwrap(), [m.id]);
        }
    }
    Ok(())
}
