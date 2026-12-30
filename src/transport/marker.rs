//! Native CLIs expose argv. They receive a generated, ID-only cue. A matching
//! synchronous hook may expand that cue once under the original assignment.
//! No callback supplies message IDs, a filesystem path, or an identity.
use crate::{
    direct,
    global::Profile,
    identity::{Host, Peer},
    native_roles,
    projects::Library,
    store::{Store, now},
};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

const TTL_MS: i64 = 24 * 60 * 60 * 1000;
const PREFIX: &str = "[HIAI] 项目协作消息 ";

fn digest(s: &str) -> Option<[u8; 32]> {
    if !s.starts_with(PREFIX) || s.len() > 16_384 {
        return None;
    }
    Some(Sha256::digest(s.as_bytes()).into())
}

// Borrow the deserializer's transient string. Never cache, echo, parse as
// instructions, or persist a user input. Other hook formats simply fall back.
fn fingerprint<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<[u8; 32]>, D::Error> {
    struct Fingerprint;
    impl serde::de::Visitor<'_> for Fingerprint {
        type Value = Option<[u8; 32]>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a native marker")
        }
        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E: serde::de::Error>(self, s: &str) -> std::result::Result<Self::Value, E> {
            if s.is_empty() {
                return Ok(None);
            }
            digest(s)
                .map(Some)
                .ok_or_else(|| E::custom("unrelated input"))
        }
    }
    d.deserialize_any(Fingerprint)
}
#[derive(Deserialize)]
struct AgyInput {
    #[serde(
        default,
        alias = "userPrompt",
        alias = "user_prompt",
        deserialize_with = "fingerprint"
    )]
    prompt: Option<[u8; 32]>,
}

#[derive(Deserialize)]
struct CodexInput {
    // Only the documented, top-level event field is a Codex queue echo.
    // Nested strings, AGY aliases and turn IDs are not delivery proofs.
    #[serde(deserialize_with = "fingerprint")]
    prompt: Option<[u8; 32]>,
}

fn echoed(host: Host, bytes: &[u8]) -> Option<Option<[u8; 32]>> {
    match host {
        Host::Codex => serde_json::from_slice::<CodexInput>(bytes)
            .ok()?
            .prompt
            .map(Some),
        Host::Agy => Some(serde_json::from_slice::<AgyInput>(bytes).ok()?.prompt),
        _ => None,
    }
}

fn seat(db: &Store, to: Peer) -> Result<Option<(String, String)>> {
    if !matches!(to.host, Host::Codex | Host::Agy) {
        return Ok(None);
    }
    let Some(grant) = Profile::discover()?.registered_id(&db.root) else {
        return Ok(None);
    };
    if Library::new(None)?.resolve(&grant)? != db.root {
        return Ok(None);
    }
    Ok(native_roles::pins(&db.conn)?
        .into_iter()
        .find(|p| p.peer == to)
        .map(|p| (grant, p.token)))
}

/// This is only a capability to expand the *existing* cue. It never changes
/// notice_at, read_at, route, the retry state or the native queue.
pub(crate) fn stage(db: &Store, to: Peer, ids: &[String], cue: &str) -> Result<()> {
    if let Some(tx) = reserve(db, to, ids, cue)? {
        tx.commit()?;
    }
    Ok(())
}

/// Keep the record invisible until spawn succeeds. PreInvocation may run
/// before the native API returns. No lock is held while awaiting that API.
pub(super) fn reserve<'a>(
    db: &'a Store,
    to: Peer,
    ids: &[String],
    cue: &str,
) -> Result<Option<Transaction<'a>>> {
    let Some(tag) = digest(cue) else {
        return Ok(None);
    };
    let Some((grant, binding)) = seat(db, to)? else {
        return Ok(None);
    };
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_native_cues(
        message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        dest TEXT NOT NULL, grant_id TEXT NOT NULL, binding TEXT NOT NULL,
        tag BLOB NOT NULL, created INTEGER NOT NULL) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS hiai_native_cue_lookup ON hiai_native_cues(dest,tag);
        CREATE INDEX IF NOT EXISTS hiai_native_cue_expiry ON hiai_native_cues(created);",
    )?;
    let at = now();
    tx.execute(
        "DELETE FROM hiai_native_cues WHERE created<?",
        [at - TTL_MS],
    )?;
    for id in ids {
        direct::check_reply(db, id, to)?;
        ensure!(tx.execute(
            "INSERT OR REPLACE INTO hiai_native_cues(message_id,dest,grant_id,binding,tag,created)
             SELECT m.id,m.dest,?1,?2,?3,?4 FROM messages m
             JOIN hiai_direct_targets d ON d.message_id=m.id AND d.grant_id=?1 AND d.binding=?2
             JOIN hiai_native_roles n ON n.address=m.dest AND n.token=?2 AND m.seq>n.after_seq
             JOIN hiai_message_kinds k ON k.message_id=m.id AND k.recipient_role=n.role AND k.silent=0
             WHERE m.id=?5 AND m.dest=?6 AND m.read_at IS NULL AND m.notice_at IS NOT NULL
             AND m.route IN ('pushing','waking')
             AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.parent=m.id)",
             params![grant,binding,tag.as_slice(),at,id,to.to_string()])?==1,"原生通知已变化");
    }
    Ok(Some(tx))
}

/// Codex must echo the exact marker. Some AGY hook versions provide
/// no prompt. Their desktop PreInvocation may claim one reserved group for
/// this exact local project, recipient and assignment only.
pub(crate) fn take(
    db: &Store,
    to: Peer,
    event: &str,
    bytes: &[u8],
    capacity: usize,
) -> Result<Vec<String>> {
    if capacity == 0
        || !matches!(
            (to.host, event),
            (Host::Codex, "UserPromptSubmit") | (Host::Agy, "PreInvocation")
        )
    {
        return Ok(vec![]);
    }
    if !db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_native_cues')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(vec![]);
    }
    let Some(prompt) = echoed(to.host, bytes) else {
        return Ok(vec![]);
    };
    let Some((grant, binding)) = seat(db, to)? else {
        return Ok(vec![]);
    };
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let at = now();
    let tag = match prompt {
        Some(tag) => tag.to_vec(),
        None if to.host == Host::Agy && db.active_agy_hook(to)? => {
            let tag:Option<Vec<u8>>=tx.query_row(
                "SELECT c.tag FROM hiai_native_cues c JOIN messages m ON m.id=c.message_id AND m.dest=c.dest
                 WHERE c.dest=? AND c.grant_id=? AND c.binding=? AND c.created BETWEEN ? AND ?
                 AND m.route IN ('pushing','agentapi_accepted') AND m.notice_at IS NOT NULL AND m.read_at IS NULL
                 AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.parent=m.id)
                 ORDER BY m.seq LIMIT 1",params![to.to_string(),grant,binding,at-TTL_MS,at],|r|r.get(0)).optional()?;
            let Some(tag) = tag else { return Ok(vec![]) };
            tag
        }
        None => return Ok(vec![]),
    };
    let mut ids=tx.prepare(
        "SELECT m.id FROM hiai_native_cues c JOIN messages m ON c.message_id=m.id AND c.dest=m.dest
         JOIN hiai_direct_targets d ON d.message_id=m.id AND d.grant_id=c.grant_id AND d.binding=c.binding
         JOIN hiai_native_roles n ON n.address=c.dest AND n.token=c.binding AND m.seq>n.after_seq
         JOIN hiai_message_kinds k ON k.message_id=m.id AND k.recipient_role=n.role AND k.silent=0
         WHERE c.dest=?1 AND c.tag=?2 AND c.grant_id=?3 AND c.binding=?4 AND c.created BETWEEN ?5 AND ?6
           AND m.read_at IS NULL AND m.notice_at IS NOT NULL
           AND m.route IN ('pushing','waking','codex_queued','agentapi_accepted','wake_queued','codex_resumed')
           AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.parent=m.id)
         ORDER BY m.seq LIMIT ?7")?.query_map(
            params![to.to_string(),tag.as_slice(),grant,binding,at-TTL_MS,at,capacity.min(direct::MAX_ITEMS) as i64],
            |r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    tx.execute(
        "DELETE FROM hiai_native_cues WHERE dest=? AND tag=? AND message_id IN (SELECT value FROM json_each(?))",
        params![to.to_string(), tag.as_slice(),serde_json::to_string(&ids)?],
    )?;
    ids.retain(|id| {
        direct::check_reply(db, id, to).is_ok()
            && crate::task_io::current_message(db, id, to).unwrap_or(false)
    });
    tx.commit()?;
    Ok(ids)
}
