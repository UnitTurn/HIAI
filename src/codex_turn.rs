//! A background hook is one-shot. Keep the turn alive independently of its
//! receiver lease. All changes, including the final Stop drain, are ordered
//! with message planning in the same project mailbox.
use crate::{
    identity::{Host, Peer},
    store::{self, Store, now},
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

#[derive(Debug, PartialEq)]
pub(crate) struct Turn {
    pub id: String,
    pub global: bool,
}

fn init(tx: &Connection) -> Result<()> {
    // Additive, including for existing v2 databases. Read-only operations
    // and senders never need to migrate the user's hooks or mailbox.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_codex_turns(
            address TEXT NOT NULL REFERENCES peers(address), turn TEXT NOT NULL,
            active INTEGER NOT NULL, global_hook INTEGER NOT NULL, updated INTEGER NOT NULL,
            PRIMARY KEY(address,turn));
         CREATE UNIQUE INDEX IF NOT EXISTS hiai_one_active_turn
            ON hiai_codex_turns(address) WHERE active=1;",
    )?;
    Ok(())
}

fn active(conn: &Connection, peer: Peer) -> Result<Option<Turn>> {
    Ok(conn
        .query_row(
            "SELECT turn,global_hook FROM hiai_codex_turns WHERE address=? AND active=1",
            [peer.to_string()],
            |r| {
                Ok(Turn {
                    id: r.get(0)?,
                    global: r.get(1)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn current(conn: &Connection, peer: Peer) -> Result<Option<Turn>> {
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_codex_turns')",
        [],
        |r| r.get::<_, bool>(0),
    )? && let Some(turn) = active(conn, peer)?
    {
        return Ok(Some(turn));
    }
    // During a live upgrade an older hook may have set lifecycle=active
    // without a turn ID. Wait for its next safe point, but never infer a
    // steer target from the CLI identity or from an abandoned legacy row.
    let at = now();
    let legacy = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND lifecycle='active'
            AND source='hook' AND touched BETWEEN ? AND ?)",
        params![peer.to_string(), at - 600_000, at],
        |r| r.get::<_, bool>(0),
    )?;
    Ok(legacy.then(|| Turn {
        id: String::new(),
        global: false,
    }))
}

fn closed(tx: &Connection, peer: Peer, id: &str) -> Result<bool> {
    Ok(!id.is_empty()
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_codex_turns WHERE address=?1 AND turn=?2 AND active=0
          UNION ALL SELECT 1 FROM closed_turn WHERE address=?1 AND turn=?2)",
            params![peer.to_string(), id],
            |r| r.get::<_, bool>(0),
        )?)
}

fn valid(turn: Option<&str>) -> Result<&str> {
    let id = turn.unwrap_or("");
    ensure!(
        id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "无效的 Codex 轮次标识"
    );
    Ok(id)
}

fn enter(tx: &Connection, peer: Peer, id: &str, global: bool) -> Result<()> {
    Store::register_in(tx, peer, "active", "hook")?;
    tx.execute(
        "INSERT INTO hiai_codex_turns(address,turn,active,global_hook,updated)
        VALUES (?1,?2,1,?3,?4) ON CONFLICT(address,turn) DO UPDATE SET
        active=1,global_hook=excluded.global_hook,updated=excluded.updated",
        params![peer.to_string(), id, global, now()],
    )?;
    Ok(())
}

fn retire(tx: &Connection, peer: Peer, id: &str) -> Result<()> {
    let addr = peer.to_string();
    tx.execute(
        "DELETE FROM receivers WHERE address=? AND role='hook'",
        [&addr],
    )?;
    tx.execute(
        "UPDATE hiai_codex_turns SET active=0,updated=? WHERE address=? AND active=1",
        params![now(), addr],
    )?;
    if !id.is_empty() {
        // The latest marker also protects earlier hook binaries still in flight.
        tx.execute(
            "INSERT OR REPLACE INTO closed_turn(address,turn) VALUES(?,?)",
            params![addr, id],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO hiai_codex_turns(address,turn,active,global_hook,updated)
            VALUES (?,?,0,0,?)",
            params![addr, id, now()],
        )?;
    }
    tx.execute(
        "DELETE FROM hiai_codex_turns WHERE address=? AND active=0 AND updated<?",
        params![addr, now() - 86_400_000],
    )?;
    Ok(())
}

/// A late --watch must never replace the foreground turn or republish
/// a previously closed one. A watcher may start before its sync companion.
pub(crate) fn arm(
    tx: &Transaction<'_>,
    peer: Peer,
    turn: Option<&str>,
    global: bool,
) -> Result<bool> {
    let id = valid(turn)?;
    init(tx)?;
    if closed(tx, peer, id)? {
        return Ok(false);
    }
    if let Some(live) = active(tx, peer)? {
        return Ok(live.id == id && live.global == global);
    }
    enter(tx, peer, id, global)?;
    Ok(true)
}

/// None means a stale event. Report only the identifiers claimed in this
/// transaction. Never put chat text into an automatically delivered cue.
pub(crate) fn boundary(
    db: &mut Store,
    peer: Peer,
    event: &str,
    turn: Option<&str>,
    global: bool,
    session_source: Option<&str>,
) -> Result<Option<Vec<String>>> {
    let id = valid(turn)?;
    let tx = db
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    init(&tx)?;
    let prior = active(&tx, peer)?;
    let ending = matches!(event, "Stop" | "Interrupt" | "SessionEnd");
    if event != "SessionStart" && closed(&tx, peer, id)? {
        // A normal SessionEnd can follow a successful Stop for the same
        // turn. It must not close a new generation that started meanwhile.
        if event != "SessionEnd"
            || prior.is_some()
            || !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM closed_turn WHERE address=? AND turn=?)",
                params![peer.to_string(), id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(None);
        }
    }
    let different = prior
        .as_ref()
        .is_some_and(|t| !t.id.is_empty() && !id.is_empty() && t.id != id);
    if different && !matches!(event, "UserPromptSubmit" | "SessionStart") {
        return Ok(None);
    }
    if event == "SessionStart" {
        // A restart can follow a crash without a matching Stop. Compaction
        // also emits SessionStart, but must preserve the running turn.
        if matches!(session_source, Some("startup" | "resume" | "clear"))
            && let Some(old) = prior.as_ref().filter(|old| old.id != id || id.is_empty())
        {
            retire(&tx, peer, &old.id)?;
            Store::register_in(&tx, peer, "idle", "hook")?;
        } else if prior.is_some() {
            Store::register_in(&tx, peer, "active", "hook")?;
        } else {
            Store::register_in(&tx, peer, "present", "hook")?;
        }
    } else if !ending {
        if let Some(old) = prior.as_ref().filter(|old| old.id != id && !id.is_empty()) {
            retire(&tx, peer, &old.id)?;
        }
        let key = prior
            .as_ref()
            .filter(|_| id.is_empty())
            .map_or(id, |t| t.id.as_str());
        enter(&tx, peer, key, global)?;
    } else if prior.is_none() {
        Store::register_in(&tx, peer, "idle", "hook")?;
    }
    store::reap(&tx, &db.root, peer)?;
    let ids = if matches!(event, "Interrupt" | "SessionEnd") {
        Vec::new()
    } else if event == "Stop" {
        Store::take_stop_pending(&tx, peer)?
    } else {
        Store::take_pending(&tx, peer)?
    };
    if ending {
        if event == "Stop" && !ids.is_empty() {
            // A Stop block continues the current turn. Keep it open until
            // a subsequent Stop with no new work. Already claimed IDs cannot loop.
            let key = prior.as_ref().map_or(id, |t| t.id.as_str());
            enter(&tx, peer, key, global)?;
        } else {
            let key = prior.as_ref().map_or(id, |t| t.id.as_str());
            retire(&tx, peer, key)?;
            crate::wake::closed(
                &tx,
                peer,
                event,
                std::env::var("HIAI_CODEX_WAKE_ID").ok().as_deref(),
            )?;
            Store::register_in(
                &tx,
                peer,
                if event == "SessionEnd" {
                    "ended"
                } else {
                    "idle"
                },
                "hook",
            )?;
        }
    }
    tx.commit()?;
    if !ids.is_empty() {
        db.traffic_changed();
    }
    Ok(Some(ids))
}

impl Store {
    /// A proxy may spend time proving it owns the active thread. Do not hold
    /// the mailbox lock over IPC. Recheck all ownership at the first write.
    pub(crate) fn reserve_steer(&self, peer: Peer, turn: &Turn, id: &str) -> Result<bool> {
        Ok(!self.reserve_live(peer, turn, id, false)?.is_empty())
    }

    pub(crate) fn reserve_live(
        &self,
        peer: Peer,
        turn: &Turn,
        id: &str,
        merge: bool,
    ) -> Result<Vec<String>> {
        if turn.id.is_empty() || peer.host != Host::Codex {
            return Ok(vec![]);
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if active(&tx, peer)?.as_ref() != Some(turn) || crate::team::managed(self, peer)? {
            return Ok(vec![]);
        }
        if turn.global
            && !crate::global::Profile::discover()?.still_enabled(&self.root, Host::Codex)
        {
            return Ok(vec![]);
        }
        let at = now();
        let n=tx.execute(&format!(
            "UPDATE messages AS m SET route='steering',notice_at=?1
             WHERE id=?2 AND dest=?3 AND route='hook_pending' AND notice_at IS NULL AND read_at IS NULL
             AND EXISTS(SELECT 1 FROM peers WHERE address=?3 AND lifecycle='active' AND source='hook')
             AND NOT EXISTS(SELECT 1 FROM receivers WHERE address=?3 AND role='hook') AND {}",
             store::AVAILABLE),params![at,id,peer.to_string()])?;
        if n != 1 {
            return Ok(vec![]);
        }
        let mut ids = vec![id.to_owned()];
        // Only concurrent ordinary writers that already chose the same
        // live-hook route. Never sweep stored/no-push mail or task waves.
        if merge && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_direct_targets')",[],|r|r.get::<_,bool>(0))? {
            let sql=format!("SELECT m.id FROM messages m
                JOIN hiai_direct_targets d ON d.message_id=m.id AND d.wave IS NULL
                JOIN hiai_direct_targets leader ON leader.message_id=?1 AND leader.wave IS NULL
                    AND d.grant_id=leader.grant_id AND d.binding=leader.binding AND d.recipient=leader.recipient
                JOIN hiai_native_roles n ON n.role=d.recipient AND n.token=d.binding AND n.address=m.dest AND n.after_seq<m.seq
                JOIN hiai_message_kinds k ON k.message_id=m.id AND k.silent=0 AND k.recipient_role=n.role
                WHERE m.dest=?2 AND m.route='hook_pending' AND m.notice_at IS NULL AND m.read_at IS NULL
                    AND NOT EXISTS(SELECT 1 FROM messages r WHERE r.parent=m.id)
                    AND {} ORDER BY m.seq LIMIT ?3",store::AVAILABLE);
            let mut candidates=tx.prepare(&sql)?;
            for row in candidates.query_map(params![id,peer.to_string(),(crate::direct::MAX_ITEMS-1) as i64],|r|r.get::<_,String>(0))? {
                ids.push(row?);
            }
            drop(candidates);
            if ids.len()>1 {
                let list=serde_json::to_string(&ids)?;
                tx.execute("UPDATE messages SET route='steering',notice_at=? WHERE route='hook_pending'
                    AND id IN (SELECT value FROM json_each(?))",params![at,list])?;
                ids=tx.prepare("SELECT id FROM messages WHERE id IN (SELECT value FROM json_each(?)) ORDER BY seq")?
                    .query_map([list],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    pub(crate) fn finish_steer(
        &self,
        id: &str,
        outcome: crate::codex_steer::Outcome,
    ) -> Result<bool> {
        use crate::codex_steer::Outcome;
        let route = match outcome {
            Outcome::Accepted => "codex_steered",
            Outcome::Uncertain => "delivery_unknown",
            Outcome::Unavailable => "hook_pending",
        };
        let changed = self.conn.execute(
            "UPDATE messages SET route=?1,notice_at=CASE WHEN ?1='hook_pending'
             THEN NULL ELSE notice_at END WHERE id=?2 AND route='steering'",
            params![route, id],
        )?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        codex_steer::Outcome,
        store::{Outgoing, Route},
    };
    use std::time::Duration;
    use uuid::Uuid;

    fn peer(host: Host) -> Peer {
        Peer {
            host,
            id: Uuid::new_v4(),
        }
    }

    #[test]
    fn only_one_path_can_claim_a_live_notice() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut db = Store::open(home.path())?;
        let mut other = Store::open(home.path())?;
        let to = peer(Host::Codex);
        let from = peer(Host::Agy);
        db.register(from, "active", "hook")?;
        let event = |db: &mut Store, event| boundary(db, to, event, Some("task"), false, None);
        event(&mut db, "UserPromptSubmit")?;
        let turn = current(&db.conn, to)?.unwrap();
        let publish = |db: &mut Store| -> Result<_> {
            let (m, _) = db.record(Outgoing {
                from,
                to,
                body: "only once",
                parent: None,
                request_key: None,
                wait: Duration::ZERO,
                lease: None,
                resume: None,
            })?;
            assert!(matches!(db.plan(&m, to, false)?, Route::Active(_)));
            Ok(m.id)
        };
        let hook_won = publish(&mut db)?;
        assert_eq!(
            event(&mut other, "PostToolUse")?.unwrap(),
            [hook_won.as_str()]
        );
        assert!(!db.reserve_steer(to, &turn, &hook_won)?);
        for outcome in [Outcome::Accepted, Outcome::Uncertain, Outcome::Unavailable] {
            let id = publish(&mut db)?;
            assert!(db.reserve_steer(to, &turn, &id)?);
            assert!(!other.reserve_steer(to, &turn, &id)?);
            assert!(event(&mut other, "PostToolUse")?.unwrap().is_empty());
            assert!(db.finish_steer(&id, outcome)?);
            let ids = event(&mut other, "PostToolUse")?.unwrap();
            if outcome == Outcome::Unavailable {
                assert_eq!(ids, [id.as_str()]);
            } else {
                assert!(ids.is_empty());
            }
            assert!(event(&mut db, "PostToolUse")?.unwrap().is_empty());
            assert!(other.get(to, &id)?.read_ms.is_none());
        }
        let crashed = publish(&mut db)?;
        assert!(db.reserve_steer(to, &turn, &crashed)?);
        db.conn
            .execute("UPDATE messages SET notice_at=1 WHERE id=?", [&crashed])?;
        assert!(event(&mut other, "Stop")?.unwrap().is_empty());
        assert!(!db.finish_steer(&crashed, Outcome::Unavailable)?);
        let row = db.get(to, &crashed)?;
        assert_eq!(row.route, "delivery_unknown");
        assert!(row.noticed_ms.is_some());
        assert_eq!(db.plan(&row, to, false)?, Route::Local("delivery_unknown"));
        assert_eq!(db.get(to, &crashed)?.route, "delivery_unknown");
        assert!(event(&mut db, "SessionEnd")?.unwrap().is_empty());
        assert_eq!(db.state(to)?.as_deref(), Some("ended"));
        Ok(())
    }

    #[test]
    fn expired_watcher_cannot_take_a_later_notice() -> Result<()> {
        use crate::events::Lease;
        let home = tempfile::tempdir()?;
        let mut db = Store::open(home.path())?;
        let to = peer(Host::Codex);
        let from = peer(Host::Agy);
        db.register(from, "active", "hook")?;
        let old = Lease::acquire(&db.root, to)?;
        let next = Lease::acquire(&db.root, to)?;
        assert!(db.arm_hook(to, Some("same"), &old, 1, false)?);
        let (m, _) = db.record(Outgoing {
            from,
            to,
            body: "old lease",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        db.conn
            .execute("UPDATE receivers SET expires=1 WHERE nonce=?", [&old.nonce])?;
        assert_eq!(db.claim(to, Some(&old), true)?, Some(vec![]));
        assert!(db.get(to, &m.id)?.noticed_ms.is_none());
        assert!(matches!(db.plan(&m, to, false)?, Route::Active(_)));
        assert!(db.arm_hook(to, Some("same"), &next, 1, false)?);
        assert_eq!(db.claim(to, Some(&old), true)?, Some(vec![]));
        assert_eq!(db.claim(to, Some(&next), false)?, Some(vec![m.id]));
        Ok(())
    }

    #[test]
    fn reboot_retires_a_crashed_turn_but_compaction_does_not() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut db = Store::open(home.path())?;
        let to = peer(Host::Codex);
        db.register(to, "active", "hook")?;
        assert_eq!(current(&db.conn, to)?.unwrap().id, ""); // live upgrade, no steer
        boundary(&mut db, to, "PostToolUse", Some("old"), false, None)?;
        boundary(&mut db, to, "SessionStart", None, false, Some("compact"))?;
        assert_eq!(current(&db.conn, to)?.unwrap().id, "old");
        assert_eq!(db.state(to)?.as_deref(), Some("active"));
        let from = peer(Host::Agy);
        db.register(from, "active", "hook")?;
        let (msg, _) = db.record(Outgoing {
            from,
            to,
            body: "after compact",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        assert!(matches!(db.plan(&msg,to,false)?,Route::Active(t) if t.id=="old"));
        boundary(&mut db, to, "SessionStart", None, false, Some("resume"))?;
        assert!(current(&db.conn, to)?.is_none());
        boundary(&mut db, to, "UserPromptSubmit", Some("new"), false, None)?;
        for event in ["PostToolUse", "SessionEnd", "Stop", "Interrupt"] {
            assert!(boundary(&mut db, to, event, Some("old"), false, None)?.is_none());
        }
        assert_eq!(current(&db.conn, to)?.unwrap().id, "new");
        boundary(&mut db, to, "Interrupt", Some("new"), false, None)?;
        assert!(current(&db.conn, to)?.is_none());
        Ok(())
    }
}
