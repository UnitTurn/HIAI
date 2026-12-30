//! Single-flight native Codex wake. A process can submit one queue entry;
//! the optional local consumer may only resume it. Followers stay available
//! to normal hooks. No host operation runs inside a write transaction.
use crate::{
    codex_presence,
    codex_status::{self, Observation},
    codex_wake::{self, Queue, Wake},
    events::Lease,
    identity::{Host, Peer},
    store::{self, Message, Store, now},
    team, transport,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use uuid::Uuid;

const TABLE: &str = "CREATE TABLE IF NOT EXISTS hiai_codex_wakes(
    address TEXT PRIMARY KEY REFERENCES peers(address),
    message_id TEXT NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    binding TEXT, native_id TEXT UNIQUE, phase TEXT NOT NULL, created INTEGER NOT NULL,
    lease TEXT, drained_seq INTEGER)";

fn enabled(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_codex_wakes')",
        [],
        |r| r.get(0),
    )?)
}

/// The original Stop and the final drain share an IMMEDIATE transaction.
/// A sender can still arrive while the worker is shutting down. Give only
/// those *new* arrivals another dispatch opportunity, never the wake itself.
pub(crate) fn closed(
    conn: &Connection,
    peer: Peer,
    event: &str,
    native: Option<&str>,
) -> Result<()> {
    if !enabled(conn)? {
        return Ok(());
    }
    let addr = peer.to_string();
    conn.execute(
        "DELETE FROM hiai_codex_wakes WHERE address=? AND phase='native'",
        [&addr],
    )?;
    if let Some(native) = native
        && matches!(event, "Stop" | "Interrupt")
    {
        conn.execute(
            "UPDATE hiai_codex_wakes SET drained_seq=CASE WHEN ?1='Stop'
             THEN (SELECT coalesce(max(seq),0) FROM messages) ELSE NULL END
             WHERE address=?2 AND native_id=?3 AND phase='running'",
            params![event, addr, native],
        )?;
    }
    Ok(())
}

fn after_drain(
    conn: &Connection,
    id: &str,
    lease: &Lease,
) -> Result<Option<(String, Option<String>)>> {
    Ok(conn.query_row("SELECT m.id,w.binding FROM hiai_codex_wakes w JOIN messages m ON m.dest=w.address
            WHERE w.message_id=? AND w.lease=? AND w.phase='running' AND m.seq>w.drained_seq
            AND m.id<>w.message_id AND m.route='wake_pending' AND m.notice_at IS NULL AND m.read_at IS NULL
            ORDER BY m.seq LIMIT 1",
        params![id,lease.nonce], |r|Ok((r.get(0)?,r.get(1)?))).optional()?)
}

/// Called after waiter and --no-push checks, under the sender's IMMEDIATE
/// transaction. A new message never causes an earlier message to be retried.
pub(crate) fn reserve(
    root: &Path,
    conn: &Connection,
    peer: Peer,
    id: &str,
    life: &str,
    evidence: Observation,
) -> Result<&'static str> {
    let addr = peer.to_string();
    if evidence == Observation::Invalid || (life == "ended" && !evidence.recoverable()) {
        return Ok("stored_offline");
    }
    if evidence != Observation::Sleeping && !enabled(conn)? {
        return Ok("pushing");
    }
    if evidence == Observation::Sleeping {
        conn.execute_batch(TABLE)?;
    }
    // A model turn can last far longer than the admission timeout. A live
    // worker retains its record for the lifetime of its OS-backed lease.
    let owner = conn
        .query_row(
            "SELECT lease FROM hiai_codex_wakes
        WHERE address=? AND phase='running'",
            [&addr],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if let Some(token) = owner {
        if Lease::alive(root, peer, &token)? {
            return Ok("wake_pending");
        }
        conn.execute(
            "DELETE FROM hiai_codex_wakes WHERE address=? AND lease=?",
            params![addr, token],
        )?;
    }
    // Retire stale admission records, never the original delivery receipt.
    conn.execute(
        "DELETE FROM hiai_codex_wakes WHERE address=?1 AND
        (created<?2 OR EXISTS(SELECT 1 FROM messages WHERE id=message_id AND read_at IS NOT NULL))",
        params![addr, now() - 60_000],
    )?;
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_codex_wakes WHERE address=?)",
        [&addr],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok("wake_pending");
    }
    if evidence != Observation::Sleeping {
        return Ok("pushing");
    }
    let binding = codex_status::pinned(conn, peer)?;
    conn.execute(
        "INSERT INTO hiai_codex_wakes(address,message_id,binding,phase,created)
        VALUES(?,?,?,'reserved',?)",
        params![addr, id, binding, now()],
    )?;
    Ok("waking")
}

/// Background hooks can outlive their own queue consumer. A late hook from
/// this process must not transition an unrelated or newly opened session.
pub(crate) fn current_worker(db: &Store, peer: Peer, native: &str) -> Result<bool> {
    if !enabled(&db.conn)? || Uuid::parse_str(native).is_err() {
        return Ok(false);
    }
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_codex_wakes
          WHERE address=? AND native_id=? AND phase='running')",
        params![peer.to_string(), native],
        |r| r.get(0),
    )?)
}

fn matches(db: &Store, peer: Peer, id: &str, phase: &str) -> Result<bool> {
    let Some(saved) = db
        .conn
        .query_row(
            &format!(
                "SELECT w.binding FROM hiai_codex_wakes w JOIN messages m ON m.id=w.message_id
          WHERE w.message_id=? AND w.phase=? AND w.address=? AND m.dest=w.address
          AND m.notice_at IS NOT NULL AND m.read_at IS NULL
          AND ((w.phase='reserved' AND m.route='waking') OR
               (w.phase='running' AND m.route='wake_queued'))
          AND NOT EXISTS(SELECT 1 FROM receivers r WHERE r.address=m.dest AND r.role='hook')
          AND {}",
                store::AVAILABLE
            ),
            params![id, phase, peer.to_string()],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    if saved != codex_status::pinned(&db.conn, peer)? || team::managed(db, peer)? {
        return Ok(false);
    }
    if saved.is_some() && crate::native_roles::active_member(db, peer)?.is_none() {
        return Ok(false);
    }
    Ok(codex_status::observe(&db.root, &db.conn, peer)? == Observation::Sleeping)
}

fn permit(db: &Store, peer: Peer, id: &str, phase: &str) -> Result<bool> {
    let tx = db.conn.unchecked_transaction()?;
    // A delayed task wake still needs the same actionable version and
    // recipient. This never makes an otherwise ineligible thread eligible.
    let valid = matches(db, peer, id, phase)?
        && crate::task_io::current_message(db, id, peer)?
        && transport::escalations_current(db, peer, &[id.to_owned()])?;
    tx.commit()?;
    Ok(valid)
}

fn launch(db: &Store, id: &str) -> Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    transport::isolate_codex(&mut cmd);
    cmd.env_remove("HIAI_CODEX_WAKE_ID")
        .arg("--project")
        .arg(&db.root)
        .args(["wake-receiver", id])
        .current_dir(&db.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        transport::private_stdio_pipes()?;
        cmd.creation_flags(0x08000000);
    }
    let mut worker = cmd.spawn().context("无法启动原会话接收进程")?;
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = worker.wait();
    });
    Ok(())
}

fn finish_queue(db: &mut Store, id: &str, queued: Queue) -> Result<(&'static str, bool)> {
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (route, native, worker) = match queued {
        Queue::Failed => ("wake_deferred", None, false),
        Queue::Uncertain => ("delivery_unknown", None, false),
        Queue::Queued {
            native_id,
            needs_worker,
        } => ("wake_queued", Some(native_id), needs_worker),
    };
    let n = tx.execute(
        "UPDATE messages SET route=?1,
        notice_at=CASE WHEN ?1='wake_deferred' THEN NULL ELSE notice_at END
        WHERE id=?2 AND route='waking' AND EXISTS(SELECT 1 FROM hiai_codex_wakes
          WHERE message_id=?2 AND phase='reserved')",
        params![route, id],
    )?;
    if n != 1 {
        return Ok(("delivery_unknown", false));
    }
    if let Some(native) = native {
        tx.execute(
            "UPDATE hiai_codex_wakes SET phase=?,native_id=? WHERE message_id=?",
            params![if worker { "queued" } else { "native" }, native, id],
        )?;
    } else {
        tx.execute("DELETE FROM hiai_codex_wakes WHERE message_id=?", [id])?;
    }
    tx.commit()?;
    Ok((route, worker))
}

pub(crate) fn submit(
    db: &mut Store,
    m: &Message,
    peer: Peer,
) -> Result<(&'static str, Option<String>)> {
    let id = m.id.as_str();
    // An older pending host item must not get run on behalf of this message.
    // A local worker additionally verifies the sole item and its complete cue.
    let outcome = codex_wake::enqueue(&db.root, peer, id, Duration::from_secs(12), |cue| {
        if !permit(db, peer, id, "reserved").unwrap_or(false)
            || codex_presence::queue_occupied(peer) != Some(false)
        {
            return false;
        }
        let ids = std::slice::from_ref(&m.id);
        if !crate::direct::reference(db, peer, ids).is_ok_and(|s| !s.is_empty()) {
            return false;
        }
        let _ = transport::marker::stage(db, peer, ids, cue);
        true
    });
    let (route, worker) = finish_queue(db, id, outcome)?;
    let warning = if worker && launch(db, id).is_err() {
        Some("已入队，本机唤醒进程未启动，请在原会话中确认".into())
    } else if route == "wake_deferred" {
        let _ = crate::events::wake(&db.root, peer);
        Some("已保留在收件箱，当前无法安全唤醒原会话".into())
    } else if route == "delivery_unknown" {
        Some("原生队列回执不确定，已保留记录，不会重投".into())
    } else {
        None
    };
    team::pulse(db);
    Ok((route, warning))
}

/// The internal entry point never accepts user text or an arbitrary thread.
/// Even a second invocation with the same message ID cannot resume it again.
fn claim(db: &mut Store, id: &str) -> Result<Option<(Peer, String, Lease)>> {
    if !enabled(&db.conn)? {
        return Ok(None);
    }
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let entry = tx
        .query_row(
            "SELECT address,native_id FROM hiai_codex_wakes
         WHERE message_id=?1 AND phase='queued' AND created>=?2",
            params![id, now() - 60_000],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((addr, native)) = entry else {
        return Ok(None);
    };
    let peer: Peer = addr.parse()?;
    ensure!(
        peer.host == Host::Codex && !Uuid::parse_str(&native)?.is_nil(),
        "原生唤醒记录无效"
    );
    let lease = Lease::acquire(&db.root, peer)?;
    ensure!(
        tx.execute(
            "UPDATE hiai_codex_wakes SET phase='running',created=?,lease=? WHERE message_id=? AND phase='queued'",
            params![now(),lease.nonce,id]
        )? == 1,
        "该唤醒已被接收"
    );
    tx.commit()?;
    Ok(Some((peer, native, lease)))
}

pub(crate) fn run(db: &mut Store, id: &str) -> Result<()> {
    let Some((peer, native, lease)) = claim(db, id)? else {
        return Ok(());
    };
    let outcome = if permit(db, peer, id, "running")? {
        codex_wake::consume(&db.root, peer, id, &native, Duration::from_secs(18), || {
            // A change in binding, host activity, or grant during preflight
            // vetoes the resume. Codex itself enforces its single writer.
            permit(db, peer, id, "running").unwrap_or(false)
        })
    } else {
        Wake::Unavailable
    };
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let route = match outcome {
        Wake::Completed => "codex_resumed",
        Wake::NeedsClient => "wake_attention",
        Wake::Busy | Wake::Unavailable => "wake_queued",
        Wake::Uncertain => "delivery_unknown",
    };
    tx.execute(
        "UPDATE messages SET route=? WHERE id=? AND route='wake_queued'",
        params![route, id],
    )?;
    let late = if outcome == Wake::Completed {
        after_drain(&tx, id, &lease)?
    } else {
        None
    };
    tx.execute(
        "DELETE FROM hiai_codex_wakes WHERE address=? AND message_id=? AND native_id=? AND lease=?",
        params![peer.to_string(), id, native, lease.nonce],
    )?;
    tx.commit()?;
    team::pulse(db);
    if let Some((next, binding)) = late
        && let Ok(_guard) = team::gate(&db.root, false)
        && binding == codex_status::pinned(&db.conn, peer)?
        && codex_status::observe(&db.root, &db.conn, peer)? == Observation::Sleeping
    {
        let m = db.get(peer, &next)?;
        if m.to == peer.to_string() && m.read_ms.is_none() && m.noticed_ms.is_none() {
            crate::delivery::native(db, &m, false, crate::delivery::Origin::Mailbox)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Outgoing, Route};

    fn fixture() -> Result<(tempfile::TempDir, Store, Peer, Peer)> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path())?;
        let from = Peer {
            host: Host::Agy,
            id: Uuid::new_v4(),
        };
        let to = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        db.register(from, "active", "hook")?;
        db.register(to, "ended", "hook")?;
        Ok((dir, db, from, to))
    }

    // Storage tests inject the already-proven presence decision, never an
    // executable, credential or entry in an actual profile.
    fn send(db: &mut Store, from: Peer, to: Peer) -> Result<(Message, &'static str)> {
        let (row, fresh) = db.record(Outgoing {
            from,
            to,
            body: "queued",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        assert!(fresh);
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let route = reserve(&db.root, &tx, to, &row.id, "ended", Observation::Sleeping)?;
        tx.execute(
            "UPDATE messages SET route=?1,notice_at=CASE WHEN ?1='waking' THEN ?2 END WHERE id=?3",
            params![route, now(), row.id],
        )?;
        tx.commit()?;
        Ok((row, route))
    }

    #[test]
    fn one_worker_owns_the_queue_and_the_hooks_take_only_followers() -> Result<()> {
        let (_home, mut db, src, to) = fixture()?;
        let mut other = Store::open(&db.root)?;
        let (leader, route) = send(&mut db, src, to)?;
        assert_eq!(route, "waking");
        let mut ids = Vec::new();
        for _ in 0..16 {
            let (m, r) = send(&mut other, src, to)?;
            assert_eq!(r, "wake_pending");
            ids.push(m.id);
        }
        let native = Uuid::new_v4().to_string();
        assert_eq!(
            finish_queue(
                &mut db,
                &leader.id,
                Queue::Queued {
                    native_id: native.clone(),
                    needs_worker: true,
                }
            )?,
            ("wake_queued", true)
        );
        let (claimed_peer, host_id, lease) = claim(&mut other, &leader.id)?.unwrap();
        assert_eq!((claimed_peer, host_id), (to, native.clone()));
        assert!(claim(&mut db, &leader.id)?.is_none());
        assert!(current_worker(&db, to, &native)?);
        assert!(!current_worker(&db, src, &native)?);
        assert!(!current_worker(&db, to, &Uuid::new_v4().to_string())?);
        assert_eq!(db.claim(to, None, true)?, Some(ids));
        assert_eq!(other.claim(to, None, true)?, Some(vec![]));
        assert!(db.get(to, &leader.id)?.read_ms.is_none());
        assert_eq!(db.plan(&leader, to, false)?, Route::Local("wake_queued"));
        db.conn
            .execute("UPDATE hiai_codex_wakes SET created=1", [])?;
        let (_, during) = send(&mut db, src, to)?;
        assert_eq!(during, "wake_pending");
        drop(lease);
        let (_, after) = send(&mut db, src, to)?;
        assert_eq!(after, "waking");
        assert_eq!(db.get(to, &leader.id)?.route, "wake_queued");
        Ok(())
    }

    #[test]
    fn late_arrival_after_the_last_stop_is_not_mistaken_for_prior_mail() -> Result<()> {
        let (_home, mut db, src, to) = fixture()?;
        let (first, _) = send(&mut db, src, to)?;
        let host = Uuid::new_v4().to_string();
        finish_queue(
            &mut db,
            &first.id,
            Queue::Queued {
                native_id: host.clone(),
                needs_worker: true,
            },
        )?;
        let (_, _, lease) = claim(&mut db, &first.id)?.unwrap();
        let (early, _) = send(&mut db, src, to)?;
        assert_eq!(db.claim(to, None, true)?, Some(vec![early.id]));
        closed(&db.conn, to, "Stop", Some(&host))?;
        assert!(after_drain(&db.conn, &first.id, &lease)?.is_none());
        let (late, route) = send(&mut db, src, to)?;
        assert_eq!(route, "wake_pending");
        assert_eq!(
            after_drain(&db.conn, &first.id, &lease)?,
            Some((late.id.clone(), None))
        );
        db.mark_read(to, &late.id)?;
        assert!(after_drain(&db.conn, &first.id, &lease)?.is_none());
        let _ = send(&mut db, src, to)?;
        closed(&db.conn, to, "Interrupt", Some(&host))?;
        assert!(after_drain(&db.conn, &first.id, &lease)?.is_none());
        Ok(())
    }

    #[test]
    fn only_a_confirmed_prelaunch_failure_releases_the_notice() -> Result<()> {
        for outcome in [
            Queue::Failed,
            Queue::Uncertain,
            Queue::Queued {
                native_id: Uuid::new_v4().to_string(),
                needs_worker: false,
            },
        ] {
            let (_home, mut db, src, to) = fixture()?;
            let (row, _) = send(&mut db, src, to)?;
            let release = outcome == Queue::Failed;
            assert!(!finish_queue(&mut db, &row.id, outcome)?.1);
            assert!(claim(&mut db, &row.id)?.is_none());
            assert_eq!(db.get(to, &row.id)?.noticed_ms.is_none(), release);
            assert_eq!(
                db.claim(to, None, true)?.unwrap().contains(&row.id),
                release
            );
            assert!(db.claim(to, None, true)?.unwrap().is_empty());
        }
        Ok(())
    }

    #[test]
    fn timed_out_owner_cannot_replace_a_newer_intent_or_replay_its_notice() -> Result<()> {
        let (_home, mut db, src, to) = fixture()?;
        let (first, _) = send(&mut db, src, to)?;
        db.conn
            .execute("UPDATE messages SET notice_at=1 WHERE id=?", [&first.id])?;
        db.conn
            .execute("UPDATE hiai_codex_wakes SET created=1", [])?;
        store::reap(&db.conn, &db.root, to)?;
        let (next, route) = send(&mut db, src, to)?;
        assert_eq!(route, "waking");
        assert_eq!(
            finish_queue(&mut db, &first.id, Queue::Failed)?,
            ("delivery_unknown", false)
        );
        assert_eq!(db.get(to, &first.id)?.route, "delivery_unknown");
        assert!(db.get(to, &first.id)?.noticed_ms.is_some());
        assert_eq!(
            finish_queue(&mut db, &next.id, Queue::Failed)?,
            ("wake_deferred", false)
        );
        assert_eq!(db.claim(to, None, true)?, Some(vec![next.id]));
        Ok(())
    }

    #[test]
    fn a_new_active_turn_vetoes_wake_and_can_receive_the_released_message() -> Result<()> {
        let (_home, mut db, src, to) = fixture()?;
        let (m, _) = send(&mut db, src, to)?;
        let hook = |db: &mut Store, event| {
            crate::codex_turn::boundary(db, to, event, Some("live"), false, None)
        };
        assert!(hook(&mut db, "UserPromptSubmit")?.unwrap().is_empty());
        assert!(!permit(&db, to, &m.id, "reserved")?);
        assert_eq!(
            finish_queue(&mut db, &m.id, Queue::Failed)?,
            ("wake_deferred", false)
        );
        assert_eq!(hook(&mut db, "PostToolUse")?, Some(vec![m.id]));
        assert!(hook(&mut db, "Stop")?.unwrap().is_empty());
        Ok(())
    }
}
