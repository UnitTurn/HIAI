//! Coalesce only messages whose own caller has selected a native push.
//! Waiting takes place outside the writer transaction. A zero timestamp is
//! terminal for this attempt, never an invitation to retry a host call.
use super::*;
use std::time::Duration;

pub(crate) fn owned_route(db: &Store, to: Peer, id: &str) -> Result<&'static str> {
    let (route, read): (String, bool) = db.conn.query_row(
        "SELECT route,read_at IS NOT NULL FROM messages WHERE id=? AND dest=?",
        params![id, to.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if read {
        return Ok("read");
    }
    Ok(match route.as_str() {
        "pushing" => "pushing",
        "codex_queued" => "codex_queued",
        "agentapi_accepted" => "agentapi_accepted",
        "delivery_unknown" => "delivery_unknown",
        "retry_pending" => "retry_pending",
        "push_failed" => "push_failed",
        "hook_notice" => "hook_notice",
        "hook_pending" => "hook_pending",
        "hook_signal" => "hook_signal",
        "silent" => "silent",
        _ => "delivery_unknown",
    })
}

pub(crate) fn native_batch(db: &Store, to: Peer, id: &str) -> Result<Vec<String>> {
    ensure!(uuid(id) && db.conn.is_autocommit(), "原生消息认领参数无效");
    if !stamp::pinned(db, id)? {
        // Only the unique caller that won Store::plan can get here.
        return Ok(vec![id.into()]);
    }
    let address = to.to_string();
    let wave: Option<String> = db.conn.query_row(
        "SELECT wave FROM hiai_direct_targets WHERE message_id=?",
        [id],
        |r| r.get(0),
    )?;
    if wave.is_none() {
        let changed=db.conn.execute(
            "UPDATE hiai_direct_targets SET ready_ms=?1 WHERE message_id=?2 AND ready_ms IS NULL
             AND EXISTS(SELECT 1 FROM messages WHERE id=?2 AND dest=?3 AND route='pushing' AND notice_at>0)",
            params![now(),id,address]
        )?;
        if changed == 0 {
            return Ok(vec![]);
        }
        // A bounded first-edge window. No poll, lease or project lock while
        // waiting, and a single dispatch never needs a later message.
        std::thread::sleep(Duration::from_millis(40));
    }
    claim(db, to, id, wave.as_deref())
}

fn claim(db: &Store, to: Peer, id: &str, wave: Option<&str>) -> Result<Vec<String>> {
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let address = to.to_string();
    let Some((grant,binding))=tx.query_row(
        "SELECT d.grant_id,d.binding FROM hiai_direct_targets d JOIN messages m ON m.id=d.message_id
         WHERE m.id=? AND m.dest=? AND m.route='pushing' AND m.notice_at>0
         AND d.wave IS ? AND (d.ready_ms>0 OR (d.wave IS NOT NULL AND d.ready_ms IS NULL))",
         params![id,address,wave], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))
    ).optional()? else {return Ok(vec![])};
    let at = now();
    let mut ids = Vec::new();
    // Task siblings were staged together under live per-notice leases.
    // Ordinary siblings were independently reserved by their own senders.
    // A hook can still win an unstaged task's row, never a native slot.
    let sql = format!(
        "SELECT m.id FROM messages m JOIN hiai_direct_targets d ON d.message_id=m.id
         WHERE d.grant_id=?1 AND d.binding=?2 AND d.wave IS ?3 AND m.dest=?4
         AND m.read_at IS NULL AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.parent=m.id)
         AND {available} AND (
           (?3 IS NULL AND d.ready_ms BETWEEN ?5 AND ?6 AND m.notice_at>0 AND m.route='pushing')
           OR (?3 IS NOT NULL AND d.ready_ms IS NULL AND m.route='stored' AND m.notice_at IS NULL))
         ORDER BY m.seq LIMIT ?7",
        available = crate::store::AVAILABLE
    );
    let mut candidates = tx
        .prepare(&sql)?
        .query_map(
            params![
                grant,
                binding,
                wave,
                address,
                at - 1500,
                at,
                MAX_ITEMS as i64
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Include the caller even when more than MAX_ITEMS arrive together.
    if !candidates.iter().any(|s| s == id) {
        candidates.truncate(MAX_ITEMS - 1);
        candidates.push(id.into());
    }
    for candidate in candidates {
        if candidate != id && wave.is_some() {
            let changed = tx.execute(
                "UPDATE messages SET route='pushing',notice_at=? WHERE id=? AND dest=?
                 AND route='stored' AND notice_at IS NULL AND read_at IS NULL",
                params![at, candidate, address],
            )?;
            if changed != 1 {
                continue;
            }
        }
        ensure!(
            tx.execute(
                "UPDATE hiai_direct_targets SET ready_ms=0 WHERE message_id=?
            AND (ready_ms>0 OR ready_ms IS NULL)",
                [&candidate]
            )? == 1,
            "通知所有权已变化"
        );
        ids.push(candidate);
    }
    let json = serde_json::to_string(&ids)?;
    let ordered = tx
        .prepare(
            "SELECT id FROM messages WHERE id IN (SELECT value FROM json_each(?)) ORDER BY seq",
        )?
        .query_map([json], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.commit()?;
    Ok(ordered)
}
