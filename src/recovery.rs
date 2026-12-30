//! Retry only a native notification that provably never left this machine.
//! The sole durable identity is the original message. No prompt or message
//! body is stored in a recovery ticket. Only the authorized adapter may
//! expand content at submission time. No managed provider is invoked.
mod queue;
mod runner;
#[cfg(test)]
mod tests;

use crate::{
    delivery::{self, Origin},
    global::{self, Profile},
    identity::{Host, Peer},
    native_roles,
    projects::Library,
    store::{Store, now},
    team, transport,
};
use anyhow::{Result, ensure};
use queue::Entry;
pub(crate) use runner::Signals;
use rusqlite::{OptionalExtension, params};
use std::{path::Path, time::Duration};
use uuid::Uuid;

// A local lock conflict says nothing about identity or host submission.
// Never discard a ticket just because the owning team is still busy.
pub(crate) fn contended(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(
        error.downcast_ref::<std::fs::TryLockError>(),
        Some(std::fs::TryLockError::WouldBlock)
    ) || matches!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error_code()),
        Some(DatabaseBusy | DatabaseLocked)
    ) || error.downcast_ref::<std::io::Error>().is_some_and(|e| {
        e.kind() == std::io::ErrorKind::WouldBlock
            || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
    })
}

// Bind the ticket to this enrollment AND this particular assignment. For
// direct, unbound peers only an original host hook in this project counts.
// A role message must never degrade to an unbound-address notification.
fn binding(db: &Store, id: &str, dest: Peer) -> Result<Option<String>> {
    if !matches!(dest.host, Host::Codex | Host::Agy) || team::managed(db, dest)? {
        return Ok(None);
    }
    let message = db
        .conn
        .query_row(
            "SELECT m.seq,k.recipient_role,
         m.sender GLOB 'operator:*' AND coalesce(m.request_key,'') GLOB 'hiai-health-lead-*'
         FROM messages m JOIN hiai_message_kinds k ON k.message_id=m.id
         WHERE m.id=?1 AND m.dest=?2 AND k.silent=0 AND m.route<>'silent'",
            params![id, dest.to_string()],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((seq, role, escalation)) = message else {
        return Ok(None);
    };
    if escalation && !crate::health::retry_allowed(db, dest, id)? {
        return Ok(None);
    }
    // Task notices may outlive the action they originally announced.
    // This is a no-op for ordinary messages and pre-task mailboxes.
    if !crate::task_io::current_message(db, id, dest)? {
        return Ok(None);
    }
    if let Some(pin) = native_roles::pins(&db.conn)?
        .into_iter()
        .find(|p| p.peer == dest)
    {
        let cutoff: i64 = db.conn.query_row(
            "SELECT after_seq FROM hiai_native_roles WHERE address=?",
            [dest.to_string()],
            |r| r.get(0),
        )?;
        if role.as_deref() != Some(&pin.role)
            || cutoff >= seq
            || Uuid::parse_str(&pin.token).is_err()
        {
            return Ok(None);
        }
        return match team::lookup(db, &pin.role) {
            Ok(current) if current == dest => Ok(Some(pin.token)),
            Err(error) if contended(&error) => Err(error),
            _ => Ok(None),
        };
    }
    let trusted: bool = db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host=? AND source='hook'
         AND lifecycle IN ('active','present','idle'))",
        params![dest.to_string(), dest.host.as_str()],
        |r| r.get(0),
    )?;
    Ok((trusted && role.is_none()).then(|| dest.id.to_string()))
}

// Followers are reserved by the core. Do not load their bodies to schedule
// delivery of a reference after a proven pre-spawn failure.
pub(crate) fn enqueue_reserved(db: &Store, id: &str, to: Peer) -> Result<bool> {
    if Uuid::parse_str(id).is_err() {
        return Ok(false);
    }
    let Some(grant) = Profile::discover()?.registered_id(&db.root) else {
        return Ok(false);
    };
    if Library::new(None)?.resolve(&grant)? != db.root {
        return Ok(false);
    }
    let Some(pin) = binding(db, id, to)? else {
        return Ok(false);
    };
    if !queue::enqueue(db, id, to, &grant, &pin, now())? {
        return Ok(false);
    }
    // The file is an empty edge-triggered hint. It never carries a path,
    // identity, credential or command from the writer.
    let dir = db.root.join(".hiai");
    if let Ok(f) = tempfile::NamedTempFile::new_in(&dir) {
        let _ = f.persist(dir.join("recovery.pulse"));
    }
    db.traffic_changed();
    Ok(true)
}

// Claims race with foreground hooks, ask receipts and other workbenches.
// Both locks are non-blocking. Neither is a SQLite transaction: reads and
// acknowledgements remain available while the native call is in progress.
fn recover(library: &Library, db: &Store, grant: &str, item: &Entry, at: i64) -> Result<()> {
    let enrollment = global::enrollment_lock(&db.root)?;
    let _team = team::gate(&db.root, false)?;
    ensure!(library.resolve(grant)? == db.root, "项目登记已变化");
    let current = grant == item.grant
        && Uuid::parse_str(&item.id).is_ok()
        && binding(db, &item.id, item.dest)?.as_deref() == Some(&item.binding);
    let task = current && crate::task_io::is_notice(db, &item.id)?;
    if !current || !queue::claim(db, item, at)? {
        // Also cleans up a ticket won by an earlier hook. A stale runner
        // cannot affect a different attempt or another runner's reservation.
        queue::cancel(db, item)?;
        db.traffic_changed();
        return Ok(());
    }
    let origin = if task {
        // A reserved retry cannot be submitted by another worker. Task
        // writes re-check their own authority immediately before spawn.
        drop(enrollment);
        Origin::Notice
    } else {
        Origin::Mailbox
    };
    let outcome = transport::submit(db, std::slice::from_ref(&item.id), item.dest, origin);
    delivery::settle(
        &outcome,
        || queue::defer(db, item, now()),
        |route| queue::finish(db, item, route),
    )?;
    db.traffic_changed();
    Ok(())
}

// Look for the next deadline using a read-only connection. Ordinary projects
// never acquire write locks or receive a recovery table on startup.
fn drain(library: &Library, grant: &str, root: &Path) -> Result<Option<Duration>> {
    match library.resolve(grant) {
        Ok(current) if current == root => {}
        Err(error) if contended(&error) => return Err(error),
        _ => return Ok(None),
    }
    let wait = |due: i64| Duration::from_millis(due.saturating_sub(now()).max(0) as u64);
    let probe = Store::inspect(root)?;
    let Some(due) = queue::deadline(&probe)? else {
        return Ok(None);
    };
    drop(probe);
    if due > now() {
        return Ok(Some(wait(due)));
    }
    let db = Store::open_registered(root)?;
    {
        let _enroll = global::enrollment_lock(root)?;
        ensure!(library.resolve(grant)? == root, "项目登记已变化");
        if queue::seal(&db, now())? {
            db.traffic_changed();
        }
    }
    // Bound one batch so an unrelated grant cannot be starved.
    for _ in 0..16 {
        let Some(item) = queue::next(&db)? else { break };
        let at = now();
        if item.due > at {
            break;
        }
        recover(library, &db, grant, &item, at)?;
    }
    Ok(queue::deadline(&db)?.map(wait))
}
