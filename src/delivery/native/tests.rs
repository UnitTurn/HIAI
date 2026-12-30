use super::*;
use crate::{identity::Host, store::Outgoing};
use std::time::Duration;
use uuid::Uuid;

fn reserved() -> Result<(tempfile::TempDir, Store, Message, Peer)> {
    let home = tempfile::tempdir()?;
    let mut db = Store::open(home.path())?;
    let from = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    let to = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    for peer in [from, to] {
        db.register(peer, "present", "test")?;
    }
    let (m, _) = db.record(Outgoing {
        from,
        to,
        body: "only here",
        request_key: None,
        parent: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    assert_eq!(db.plan(&m, to, false)?, Route::Native);
    Ok((home, db, m, to))
}

#[test]
fn confirmed_or_uncertain_commits_once_and_never_unlocks_a_second_notice() -> Result<()> {
    for (outcome, expected) in [
        (
            NativeOutcome::Accepted("agentapi_accepted"),
            "agentapi_accepted",
        ),
        (NativeOutcome::Accepted("codex_queued"), "codex_queued"),
        (
            NativeOutcome::Unknown("private output".into()),
            "delivery_unknown",
        ),
        (NativeOutcome::Accepted("foreign-route"), "delivery_unknown"),
    ] {
        let (_home, mut db, m, to) = reserved()?;
        let (route, warning) = finish(&db, &m.id, &outcome, |_| panic!("must not retry"))?;
        assert_eq!(route, expected);
        assert_eq!(warning.is_some(), route == "delivery_unknown");
        assert!(!warning.unwrap_or_default().contains("private"));
        assert_eq!(db.plan(&m, to, false)?, Route::Local(expected));
        assert!(db.claim(to, None, true)?.unwrap().is_empty());
        assert!(db.get(to, &m.id)?.read_ms.is_none());
        let mut writes = 0;
        let recovered = settle(
            &outcome,
            || panic!("must not defer"),
            |s| {
                writes += 1;
                assert_eq!(s, expected);
                Ok(())
            },
        )?;
        assert_eq!(recovered.0, route);
        assert_eq!(writes, 1);
    }
    Ok(())
}

#[test]
fn only_proven_not_sent_can_move_a_reservation_to_recovery() -> Result<()> {
    for accepted in [Ok(true), Ok(false), Err(anyhow::anyhow!("unavailable"))] {
        let (_home, mut db, m, to) = reserved()?;
        let pending = matches!(accepted, Ok(true));
        let mut attempts = 0;
        let outcome = NativeOutcome::NotSent("not a receipt".into());
        let (route, warning) = finish(&db, &m.id, &outcome, |db| {
            attempts += 1;
            assert_eq!(db.get(to, &m.id)?.route, "pushing");
            if pending {
                db.conn.execute(
                    "UPDATE messages SET route='retry_pending',notice_at=NULL WHERE id=?",
                    [&m.id],
                )?;
            }
            accepted
        })?;
        assert_eq!(attempts, 1);
        assert!(warning.is_some());
        assert_eq!(
            route,
            if pending {
                "retry_pending"
            } else {
                "push_failed"
            }
        );
        let row = db.get(to, &m.id)?;
        assert_eq!(row.route, route);
        assert_eq!(row.body, m.body);
        assert!(row.noticed_ms.is_none());
        if !pending {
            assert_eq!(db.claim(to, None, true)?.unwrap(), [m.id]);
        }
        let next = settle(
            &outcome,
            || Ok(pending),
            |_| panic!("cannot invent a receipt"),
        )?;
        assert_eq!(next.0, route);
    }
    Ok(())
}
