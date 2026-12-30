//! Delivery envelopes live outside the mailbox. A rendering never consumes
//! an unread item and the metadata table never contains message text.
mod batch;
mod packet;
mod stamp;

use crate::{
    identity::{Host, Peer},
    store::{Store, now},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) use batch::{native_batch, owned_route};
pub(crate) use packet::{hook_packet, reference, render};
pub(crate) use stamp::{check_reply, pin, pin_notice};

pub(crate) const MAX_ITEMS: usize = 16;
pub(crate) const STOP_WINDOW: usize = 50;
const MAX_BYTES: usize = 16 * 1024;
const MAX_TEXT: usize = 2048;

// Codex can replace large, model-visible hook replies with a file preview.
// This UTF-8 limit includes the command, optional role hint and action data.
// Other transports do not share that hook-specific limit.
pub(crate) fn hook_limit(peer: Peer) -> usize {
    if peer.host == Host::Codex {
        7 * 1024
    } else {
        MAX_BYTES
    }
}

fn exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

fn uuid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
}

// Record only the shape prepared for this channel. A subsequent expansion
// can replace "reference". Transport receipts and read_at stay independent.
fn remember(tx: &Connection, entries: &[(&str, &str, bool)]) -> Result<bool> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_delivery_meta(
            message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            mode TEXT NOT NULL CHECK(mode IN ('direct','prefetch','reference')),
            batch_size INTEGER NOT NULL CHECK(batch_size BETWEEN 1 AND 16),
            truncated INTEGER NOT NULL CHECK(truncated IN (0,1))
         ) WITHOUT ROWID;",
    )?;
    let mut changed = 0;
    {
        let mut write = tx.prepare(
            "INSERT INTO hiai_delivery_meta(message_id,mode,batch_size,truncated) VALUES(?,?,?,?)
             ON CONFLICT(message_id) DO UPDATE SET mode=excluded.mode,batch_size=excluded.batch_size,truncated=excluded.truncated
             WHERE mode<>excluded.mode OR batch_size<>excluded.batch_size OR truncated<>excluded.truncated"
        )?;
        for &(id, mode, truncated) in entries {
            changed += write.execute(params![id, mode, entries.len() as i64, truncated])?;
        }
    }
    Ok(changed != 0)
}

/// The caller supplies only messages already selected for its own surface.
/// No query here can add mail, recipients or other members of a batch.
pub(crate) fn annotate(db: &Store, messages: &mut [Value]) -> Result<()> {
    if messages.is_empty() || !exists(&db.conn, "hiai_delivery_meta")? {
        return Ok(());
    }
    let mut query = db
        .conn
        .prepare("SELECT mode,batch_size,truncated FROM hiai_delivery_meta WHERE message_id=?")?;
    for msg in messages {
        let Some(id) = msg["id"].as_str().filter(|id| uuid(id)) else {
            continue;
        };
        let meta = query
            .query_row([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })
            .optional()?;
        if let Some((mode, size, truncated)) = meta
            && matches!(mode.as_str(), "direct" | "prefetch" | "reference")
            && (1..=MAX_ITEMS as i64).contains(&size)
        {
            msg["delivery"] = json!({"mode":mode,"batch_size":size,"truncated":truncated});
        }
    }
    Ok(())
}
