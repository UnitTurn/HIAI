use super::*;
use crate::{
    identity::Host,
    store::{Outgoing, Route, now},
};
use std::time::Duration;
use tempfile::TempDir;
use uuid::Uuid;

const GRANT: &str = "00000000-0000-4000-8000-000000000001";
const BINDING: &str = "00000000-0000-4000-8000-000000000002";

fn mailbox() -> Result<(TempDir, Store, Peer)> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path())?;
    let dest = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    db.register(dest, "present", "test")?;
    Ok((dir, db, dest))
}

// Stop at the reservation. No host invocation or real project is involved.
fn pushing(db: &mut Store, dest: Peer) -> Result<String> {
    let from = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    db.register(from, "present", "test")?;
    let (m, _) = db.record(Outgoing {
        from,
        to: dest,
        body: "queue test",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    assert_eq!(db.plan(&m, dest, false)?, Route::Native);
    Ok(m.id)
}

fn pending(db: &mut Store, dest: Peer, at: i64) -> Result<Entry> {
    let id = pushing(db, dest)?;
    assert!(enqueue(db, &id, dest, GRANT, BINDING, at)?);
    let item = next(db)?.unwrap();
    assert_eq!(item.id, id);
    Ok(item)
}

#[test]
fn read_only_legacy_and_original_message_guards() -> Result<()> {
    let (dir, mut db, dest) = mailbox()?;
    let reader = Store::inspect(dir.path())?;
    assert!(next(&reader)?.is_none());
    let id = pushing(&mut db, dest)?;
    db.conn.execute(
        "UPDATE hiai_message_kinds SET silent=1 WHERE message_id=?",
        [&id],
    )?;
    assert!(!enqueue(&db, &id, dest, GRANT, BINDING, now())?);
    db.conn.execute(
        "INSERT INTO messages(id,sender,dest,body,parent,created)
         SELECT 'reply',dest,sender,'test',id,created FROM messages WHERE id=?",
        [&id],
    )?;
    db.conn.execute(
        "UPDATE hiai_message_kinds SET silent=0 WHERE message_id=?",
        [&id],
    )?;
    assert!(!enqueue(&db, &id, dest, GRANT, BINDING, now())?);
    let seen = pushing(&mut db, dest)?;
    db.mark_read(dest, &seen)?;
    assert!(!enqueue(&db, &seen, dest, GRANT, BINDING, now())?);
    let sent = pushing(&mut db, dest)?;
    db.finish_push(&sent, "delivery_unknown")?;
    assert!(!enqueue(&db, &sent, dest, GRANT, BINDING, now())?);
    assert!(!installed(&reader)?);
    let item = pending(&mut db, dest, now())?;
    assert_eq!(next(&reader)?.unwrap().id, item.id);
    assert_eq!(db.get(dest, &item.id)?.noticed_ms, None);
    Ok(())
}

#[test]
fn two_workers_and_late_results_cannot_reuse_a_reservation() -> Result<()> {
    let (dir, mut db, dest) = mailbox()?;
    let a = pending(&mut db, dest, now())?;
    let worker = Store::open_registered(dir.path())?;
    let b = next(&worker)?.unwrap();
    assert!(!claim(&db, &a, a.due - 1)?);
    assert!(!defer(&worker, &b, b.due)?);
    finish(&worker, &b, "delivery_unknown")?;
    assert!(claim(&db, &a, a.due)?);
    assert!(!claim(&worker, &b, b.due)?);
    assert!(!enqueue(&worker, &a.id, dest, GRANT, BINDING, a.due)?);
    cancel(&worker, &b)?;
    assert!(defer(&db, &a, a.due)?);
    cancel(&worker, &b)?;
    let retry = next(&worker)?.unwrap();
    assert!(!claim(&worker, &b, retry.due)?);
    let mut changed = retry.clone();
    changed.binding = Uuid::new_v4().to_string();
    cancel(&db, &changed)?;
    assert!(!claim(&db, &changed, retry.due)?);
    assert!(claim(&worker, &retry, retry.due)?);
    finish(&db, &a, "delivery_unknown")?;
    assert!(!defer(&db, &a, retry.due)?);
    assert!(finish(&worker, &retry, "push_failed").is_err());
    finish(&worker, &retry, "agentapi_accepted")?;
    finish(&db, &retry, "delivery_unknown")?;
    let m = db.get(dest, &a.id)?;
    assert_eq!(m.route, "agentapi_accepted");
    assert_eq!(m.noticed_ms, Some(retry.due));
    assert!(next(&db)?.is_none());
    Ok(())
}

#[test]
fn stale_pending_rows_are_visible_and_cleanup_preserves_receipts() -> Result<()> {
    let (_dir, mut db, dest) = mailbox()?;
    let at = now();
    let later = pending(&mut db, dest, at + 100)?;
    let first = pending(&mut db, dest, at)?;
    db.mark_read(dest, &first.id)?;
    assert_eq!(next(&db)?.unwrap().id, first.id);
    assert!(!claim(&db, &first, first.due)?);
    cancel(&db, &first)?;
    assert!(db.get(dest, &first.id)?.read_ms.is_some());
    assert_eq!(db.claim(dest, None, true)?, Some(vec![later.id.clone()]));
    let stamp = db.get(dest, &later.id)?.noticed_ms.unwrap();
    assert_eq!(next(&db)?.unwrap().id, later.id);
    assert!(!claim(&db, &later, later.due)?);
    cancel(&db, &later)?;
    let m = db.get(dest, &later.id)?;
    assert_eq!(m.route, "hook_notice");
    assert_eq!(m.noticed_ms, Some(stamp));
    assert!(next(&db)?.is_none());
    Ok(())
}

#[test]
fn failed_claim_rolls_back_and_a_late_read_stops_backoff() -> Result<()> {
    let (_dir, mut db, dest) = mailbox()?;
    let item = pending(&mut db, dest, now())?;
    db.conn.execute_batch(
        "CREATE TEMP TRIGGER fail_claim BEFORE UPDATE OF claimed_at ON hiai_push_recovery
         BEGIN SELECT RAISE(ABORT,'simulated write failure'); END;",
    )?;
    assert!(claim(&db, &item, item.due).is_err());
    let m = db.get(dest, &item.id)?;
    assert_eq!(m.route, "retry_pending");
    assert_eq!(m.noticed_ms, None);
    assert_eq!(next(&db)?.unwrap().id, item.id);
    db.conn.execute_batch("DROP TRIGGER temp.fail_claim")?;
    assert!(claim(&db, &item, item.due)?);
    db.mark_read(dest, &item.id)?;
    assert!(!defer(&db, &item, item.due)?);
    assert!(db.get(dest, &item.id)?.read_ms.is_some());
    assert!(next(&db)?.is_none());
    Ok(())
}

#[test]
fn crash_and_unknown_outcome_never_reopen_a_notice() -> Result<()> {
    let (dir, mut db, dest) = mailbox()?;
    let lost = pending(&mut db, dest, now() - 120_000)?;
    assert!(claim(&db, &lost, lost.due)?);
    drop(db);
    let mut db = Store::open_registered(dir.path())?;
    assert!(next(&db)?.is_none());
    assert!(!claim(&db, &lost, now())?);
    assert_eq!(db.claim(dest, None, true)?, Some(vec![]));
    assert!(!defer(&db, &lost, now())?);
    let m = db.get(dest, &lost.id)?;
    assert_eq!(m.route, "delivery_unknown");
    assert_eq!(m.noticed_ms, Some(lost.due));
    let uncertain = pending(&mut db, dest, now())?;
    assert!(claim(&db, &uncertain, uncertain.due)?);
    finish(&db, &uncertain, "delivery_unknown")?;
    assert!(!defer(&db, &uncertain, uncertain.due)?);
    assert_eq!(db.claim(dest, None, true)?, Some(vec![]));
    Ok(())
}

#[test]
fn abandoned_claim_has_one_final_deadline_and_never_requeues() -> Result<()> {
    let (_dir, mut db, dest) = mailbox()?;
    assert!(deadline(&db)?.is_none());
    let item = pending(&mut db, dest, now())?;
    assert_eq!(deadline(&db)?, Some(item.due));
    assert!(claim(&db, &item, item.due)?);
    let at = item.due + 60_000;
    assert_eq!(deadline(&db)?, Some(at));
    assert!(!seal(&db, at - 1)?);
    assert!(seal(&db, at)?);
    assert!(!seal(&db, at + 1)?);
    assert!(deadline(&db)?.is_none());
    assert!(!defer(&db, &item, at)?);
    assert_eq!(db.get(dest, &item.id)?.route, "delivery_unknown");
    assert_eq!(db.claim(dest, None, true)?, Some(vec![]));
    Ok(())
}

#[test]
fn bounded_backoff_then_one_hook_can_receive() -> Result<()> {
    let (_dir, mut db, dest) = mailbox()?;
    let mut at = now();
    let id = pending(&mut db, dest, at)?.id;
    for (n, seconds) in [2, 5, 15, 45, 120, 300, 600].into_iter().enumerate() {
        let item = next(&db)?.unwrap();
        assert_eq!(item.attempt, n as u32 + 1);
        assert_eq!(item.due, at + seconds * 1000);
        assert!(claim(&db, &item, item.due)?);
        assert!(next(&db)?.is_none());
        at = item.due + 10;
        assert_eq!(defer(&db, &item, at)?, n < 6);
    }
    assert!(next(&db)?.is_none());
    let m = db.get(dest, &id)?;
    assert_eq!(m.route, "push_failed");
    assert_eq!(m.noticed_ms, None);
    assert_eq!(db.claim(dest, None, true)?, Some(vec![id]));
    assert_eq!(db.claim(dest, None, true)?, Some(vec![]));
    Ok(())
}
