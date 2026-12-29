//! Project grant partitions every lookup. Membership snapshots never follow
//! a role name to a different session or a new binding of the same session.
use super::*;
use sha2::{Digest, Sha256};

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS hiai_discussions(
 id TEXT PRIMARY KEY, grant_id TEXT NOT NULL, title TEXT NOT NULL, creator TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('open','closed','archived')), task_id TEXT,
 created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
 version INTEGER NOT NULL CHECK(version>=1), last_seq INTEGER NOT NULL DEFAULT 0,
 conclusion TEXT, disagreements TEXT, next_steps TEXT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS hiai_discuss_members(
 room TEXT NOT NULL REFERENCES hiai_discussions(id), role TEXT NOT NULL,
 address TEXT NOT NULL, binding TEXT NOT NULL, slot INTEGER NOT NULL,
 cursor INTEGER NOT NULL DEFAULT 0, asked_seq INTEGER,
 PRIMARY KEY(room,role), UNIQUE(room,address), UNIQUE(room,slot)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS hiai_discuss_actor ON hiai_discuss_members(address,binding,role,room);
CREATE TABLE IF NOT EXISTS hiai_discuss_posts(
 room TEXT NOT NULL REFERENCES hiai_discussions(id), seq INTEGER NOT NULL,
 version INTEGER NOT NULL, author TEXT NOT NULL, text TEXT NOT NULL,
 created_ms INTEGER NOT NULL, targets TEXT NOT NULL,
 PRIMARY KEY(room,seq), UNIQUE(room,version),
 FOREIGN KEY(room,author) REFERENCES hiai_discuss_members(room,role)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS hiai_discuss_keys(
 grant_id TEXT NOT NULL, role TEXT NOT NULL, op_key TEXT NOT NULL,
 fingerprint BLOB NOT NULL, room TEXT NOT NULL REFERENCES hiai_discussions(id),
 PRIMARY KEY(grant_id,role,op_key)
) WITHOUT ROWID;";

pub(super) fn installed(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_discussions')",
        [],
        |r| r.get(0),
    )?)
}

fn fingerprint(s: &Scope<'_>, request: &Value) -> Result<Vec<u8>> {
    Ok(Sha256::digest(serde_json::to_vec(&(&s.me, request))?).to_vec())
}

pub(super) fn replay(s: &Scope<'_>, req: &Request<'_>) -> Result<Option<String>> {
    let Some(key) = req.key else { return Ok(None) };
    let row =
        s.db.conn
            .query_row(
                "SELECT fingerprint,room FROM hiai_discuss_keys
        WHERE grant_id=? AND role=? AND op_key=?",
                params![s.grant, s.me.role, key],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
    if let Some((saved, room)) = row {
        ensure!(
            fingerprint(s, req.value)? == saved,
            "讨论操作键已用于其他内容或角色绑定"
        );
        return Ok(Some(room));
    }
    Ok(None)
}

pub(super) fn remember(s: &Scope<'_>, key: &str, v: &Value, room: &str) -> Result<()> {
    s.db.conn.execute(
        "INSERT INTO hiai_discuss_keys(grant_id,role,op_key,fingerprint,room)
        VALUES(?,?,?,?,?)",
        params![s.grant, s.me.role, key, fingerprint(s, v)?, room],
    )?;
    Ok(())
}

pub(super) fn mine(s: &Scope<'_>) -> Result<Vec<String>> {
    let mut stmt = s.db.conn.prepare(
        "SELECT g.id FROM hiai_discuss_members m
        JOIN hiai_discussions g ON m.room=g.id
        WHERE g.grant_id=? AND m.address=? AND m.binding=? AND m.role=?
        ORDER BY g.updated_ms DESC, g.id",
    )?;
    Ok(stmt
        .query_map(
            params![s.grant, s.me.address, s.me.binding, s.me.role],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn add(conn: &Connection, room: &str, seat: &Pin, slot: usize) -> Result<()> {
    ensure!(!seat.managed && slot < 9, "讨论成员数量超限或身份无效");
    conn.execute(
        "INSERT INTO hiai_discuss_members(room,role,address,binding,slot)
        VALUES(?,?,?,?,?)",
        params![room, seat.role, seat.address, seat.binding, slot as i64],
    )
    .context("讨论成员重复或仍保留旧绑定")?;
    Ok(())
}

pub(super) fn invite(s: &Scope<'_>, req: &Request<'_>, room: &str, prior: &[Pin]) -> Result<()> {
    let manual = req.names("members", 8)?;
    let skills = req.names("skills", 24)?;
    ensure!(
        !skills.is_empty() || req.value.get("count").is_none(),
        "指定自动人数时需要技能"
    );
    let count = if skills.is_empty() {
        0
    } else {
        req.number("count", 1, 1, 8)? as usize
    };
    let amount = manual.len() + count;
    let limit = if prior.iter().any(Pin::operator) {
        9
    } else {
        8
    };
    ensure!(
        amount > 0 && prior.len() + amount <= limit,
        "请另邀至少一位成员，桌面角色总数最多八位"
    );
    let exclude = prior
        .iter()
        .map(|p| p.address.parse::<Peer>())
        .collect::<Result<Vec<_>>>()?;
    let peers = capabilities::invitees(s.db, s.grant, s.actor, &manual, &skills, count, &exclude)?;
    ensure!(peers.len() == amount, "找不到足够的可用讨论成员");
    for (index, peer) in peers.iter().enumerate() {
        let pin = s
            .team
            .eligible()
            .find(|pin| !pin.managed && pin.address == peer.to_string())
            .context("成员资格已变化")?;
        ensure!(
            !prior
                .iter()
                .any(|p| p.role == pin.role || p.address == pin.address),
            "该成员已在讨论中"
        );
        add(&s.db.conn, room, pin, prior.len() + index)?;
    }
    Ok(())
}
