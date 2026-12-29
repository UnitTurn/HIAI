//! One durable retry schedule per original message. A claim has no lease:
//! after a crash the host may already have accepted the notice.
use crate::{identity::Peer, intent, store::Store};
use anyhow::{Result, ensure};
use rusqlite::{Transaction, TransactionBehavior, params};

// Attempt 1 is the first retry, not the original native submission.
const BACKOFF_MS: &[i64] = &[2_000, 5_000, 15_000, 45_000, 120_000, 300_000, 600_000];
const UNCERTAIN_AFTER: i64 = 60_000;

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub id: String,
    pub dest: Peer,
    pub grant: String,
    pub binding: String,
    pub attempt: u32,
    pub due: i64,
}

fn installed(db: &Store) -> Result<bool> {
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_push_recovery')",
        [],
        |r| r.get(0),
    )?)
}

// A legacy v2 mailbox can lack the optional classification table.
fn eligible(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    let ordinary = if intent::installed(tx)? {
        "AND NOT EXISTS(SELECT 1 FROM hiai_message_kinds WHERE message_id=m.id AND silent<>0)"
    } else {
        ""
    };
    Ok(tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.id=? AND m.read_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM messages r WHERE r.parent=m.id) {ordinary})"
        ),
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn enqueue(
    db: &Store,
    id: &str,
    dest: Peer,
    grant: &str,
    binding: &str,
    at: i64,
) -> Result<bool> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    if !eligible(&tx, id)? {
        return Ok(false);
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_push_recovery(
           message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
           dest TEXT NOT NULL, grant_id TEXT NOT NULL, binding TEXT NOT NULL,
           attempt INTEGER NOT NULL CHECK(attempt>=1), due INTEGER NOT NULL, claimed_at INTEGER
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS hiai_push_due ON hiai_push_recovery(due,message_id)
         WHERE claimed_at IS NULL;",
    )?;
    // Never replace a claim, even if a delayed copy of the original failure
    // arrives while a retry has put the message back into 'pushing'.
    if tx.execute(
        "UPDATE messages SET route='retry_pending',notice_at=NULL
         WHERE id=?1 AND dest=?2 AND route='pushing' AND notice_at>0
         AND NOT EXISTS(SELECT 1 FROM hiai_push_recovery WHERE message_id=?1)",
        params![id, dest.to_string()],
    )? != 1
    {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO hiai_push_recovery(message_id,dest,grant_id,binding,attempt,due)
         VALUES(?,?,?,?,1,?)",
        params![
            id,
            dest.to_string(),
            grant,
            binding,
            at.saturating_add(BACKOFF_MS[0])
        ],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Do not join against current mailbox eligibility. A hook or a receipt can
/// win while the worker sleeps, and the pending record still needs cleanup.
pub(super) fn next(db: &Store) -> Result<Option<Entry>> {
    if !installed(db)? {
        return Ok(None);
    }
    let mut stmt = db.conn.prepare(
        "SELECT message_id,dest,grant_id,binding,attempt,due FROM hiai_push_recovery
         WHERE claimed_at IS NULL ORDER BY due,message_id LIMIT 1",
    )?;
    let mut rows = stmt.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(Entry {
        id: row.get(0)?,
        dest: row.get::<_, String>(1)?.parse()?,
        grant: row.get(2)?,
        binding: row.get(3)?,
        attempt: row.get(4)?,
        due: row.get(5)?,
    }))
}

// Even when a process exits in the middle of a native call, another manager
// (or the next startup) can give the reservation a final, honest status.
// A crash deadline is never a retry lease.
pub(super) fn deadline(db: &Store) -> Result<Option<i64>> {
    if !installed(db)? {
        return Ok(None);
    }
    let (pending, reserved): (Option<i64>, Option<i64>) = db.conn.query_row(
        "SELECT MIN(due) FILTER (WHERE claimed_at IS NULL), MIN(claimed_at)
         FROM hiai_push_recovery",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(pending
        .into_iter()
        .chain(reserved.map(|ts| ts.saturating_add(UNCERTAIN_AFTER)))
        .min())
}

pub(super) fn seal(db: &Store, at: i64) -> Result<bool> {
    if !installed(db)? {
        return Ok(false);
    }
    let before = at.saturating_sub(UNCERTAIN_AFTER);
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let n = tx.execute(
        "UPDATE messages AS m SET route='delivery_unknown'
         WHERE m.id IN (SELECT message_id FROM hiai_push_recovery WHERE claimed_at<=?1)
          AND m.route='pushing' AND EXISTS (
            SELECT 1 FROM hiai_push_recovery q WHERE q.message_id=m.id
             AND q.dest=m.dest AND q.claimed_at=m.notice_at)",
        [before],
    )?;
    tx.execute(
        "DELETE FROM hiai_push_recovery WHERE claimed_at<=?",
        [before],
    )?;
    tx.commit()?;
    Ok(n > 0)
}

/// Take the writer lock before comparing the full snapshot. Until commit,
/// updates by message ID refer to this exact attempt and reservation.
fn matching<'a>(db: &'a Store, item: &Entry, claimed: bool) -> Result<Option<Transaction<'a>>> {
    if !installed(db)? {
        return Ok(None);
    }
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let matches: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_push_recovery
         WHERE message_id=? AND dest=? AND grant_id=? AND binding=? AND attempt=? AND due=?
         AND (claimed_at IS NOT NULL)=?)",
        params![
            item.id,
            item.dest.to_string(),
            item.grant,
            item.binding,
            item.attempt,
            item.due,
            claimed
        ],
        |r| r.get(0),
    )?;
    Ok(matches.then_some(tx))
}

pub(super) fn claim(db: &Store, item: &Entry, at: i64) -> Result<bool> {
    if at < item.due {
        return Ok(false);
    }
    let Some(tx) = matching(db, item, false)? else {
        return Ok(false);
    };
    if !eligible(&tx, &item.id)?
        || tx.execute(
            "UPDATE messages SET route='pushing',notice_at=?
             WHERE id=? AND dest=? AND route='retry_pending' AND notice_at IS NULL",
            params![at, item.id, item.dest.to_string()],
        )? != 1
    {
        return Ok(false);
    }
    tx.execute(
        "UPDATE hiai_push_recovery SET claimed_at=? WHERE message_id=?",
        params![at, item.id],
    )?;
    tx.commit()?;
    Ok(true)
}

fn remove(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute("DELETE FROM hiai_push_recovery WHERE message_id=?", [id])?;
    Ok(())
}

// A legacy hook can set notice_at without recognizing the new route.
fn retire(tx: &Transaction<'_>, item: &Entry) -> Result<()> {
    tx.execute(
        "UPDATE messages AS m SET route=CASE
           WHEN read_at IS NOT NULL OR EXISTS(SELECT 1 FROM messages r WHERE r.parent=m.id) THEN 'read'
           WHEN notice_at IS NOT NULL THEN 'hook_notice'
           ELSE 'push_failed' END
         WHERE id=? AND dest=? AND route='retry_pending'",
        params![item.id, item.dest.to_string()],
    )?;
    remove(tx, &item.id)
}

/// The caller has confirmed NotSent. A timeout or a lost result must never
/// reach this path. Store::reap may already have sealed an uncertain push.
pub(super) fn defer(db: &Store, item: &Entry, at: i64) -> Result<bool> {
    let Some(tx) = matching(db, item, true)? else {
        return Ok(false);
    };
    let released = tx.execute(
        "UPDATE messages SET route='retry_pending',notice_at=NULL
         WHERE id=?1 AND dest=?2 AND route='pushing'
         AND notice_at=(SELECT claimed_at FROM hiai_push_recovery WHERE message_id=?1)",
        params![item.id, item.dest.to_string()],
    )?;
    let mut queued = false;
    if released == 0 {
        remove(&tx, &item.id)?;
    } else if let Some(delay) = BACKOFF_MS.get(item.attempt as usize)
        && eligible(&tx, &item.id)?
    {
        tx.execute(
            "UPDATE hiai_push_recovery SET claimed_at=NULL,attempt=attempt+1,due=?
             WHERE message_id=?",
            params![at.saturating_add(*delay), item.id],
        )?;
        queued = true;
    } else {
        retire(&tx, item)?;
    }
    tx.commit()?;
    Ok(queued)
}

pub(super) fn finish(db: &Store, item: &Entry, route: &str) -> Result<()> {
    ensure!(
        matches!(
            route,
            "codex_queued" | "agentapi_accepted" | "delivery_unknown"
        ),
        "无效的推送恢复结果"
    );
    let Some(tx) = matching(db, item, true)? else {
        return Ok(());
    };
    tx.execute(
        "UPDATE messages SET route=?3 WHERE id=?1 AND dest=?2 AND route='pushing'
         AND notice_at=(SELECT claimed_at FROM hiai_push_recovery WHERE message_id=?1)",
        params![item.id, item.dest.to_string(), route],
    )?;
    remove(&tx, &item.id)?;
    tx.commit()?;
    Ok(())
}

/// The parent also calls this when the project grant or binding has expired.
pub(super) fn cancel(db: &Store, item: &Entry) -> Result<()> {
    let Some(tx) = matching(db, item, false)? else {
        return Ok(());
    };
    retire(&tx, item)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests;
