use super::*;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

// A binding-specific declaration is not a team config edit. Retired pins
// and a later registration of the same directory have disjoint keys.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS hiai_capabilities(
    seat BLOB PRIMARY KEY, card TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS hiai_capability_keys(
    grant_id TEXT NOT NULL, actor TEXT NOT NULL, op_key TEXT NOT NULL, digest BLOB NOT NULL,
    PRIMARY KEY(grant_id,actor,op_key)
) WITHOUT ROWID;";

fn seat(grant: &str, pin: &Pin) -> Result<Vec<u8>> {
    Ok(Sha256::digest(serde_json::to_vec(&("capability-1", grant, pin))?).to_vec())
}

// The opaque integer also changes for two distinct, unedited default cards
// on opposite sides of a rebind. No raw token is sent to a browser.
fn version(key: &[u8], card: &Card) -> Result<u64> {
    let mut hash = Sha256::new();
    hash.update(key);
    hash.update(serde_json::to_vec(card)?);
    let bytes = hash.finalize();
    Ok(1 + bytes[..6]
        .iter()
        .fold(0u64, |n, &b| (n << 8) | u64::from(b)))
}

fn installed(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [table],
        |r| r.get(0),
    )?)
}

impl Pool {
    pub(crate) fn load(
        conn: &Connection,
        grant: &str,
        team: &Roster,
        me: &Pin,
        at: i64,
    ) -> Result<Self> {
        let saved = installed(conn, "hiai_capabilities")?;
        let mut entries = Vec::new();
        for (pin, title, host, eligible, defaults) in team.cards() {
            let key = seat(grant, pin)?;
            let raw: Option<String> = if saved {
                conn.query_row(
                    "SELECT card FROM hiai_capabilities WHERE seat=?",
                    [&key],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            let card = match raw {
                Some(value) => serde_json::from_str::<Card>(&value)
                    .map_err(|_| anyhow::anyhow!("能力卡记录格式无效"))?,
                None => Card {
                    skills: defaults.skills.clone(),
                    capacity: defaults.capacity,
                    available: true,
                    summary: String::new(),
                    revision: 0,
                },
            };
            card.check()?;
            entries.push(Entry {
                pin: pin.clone(),
                title: title.into(),
                host,
                eligible,
                version: version(&key, &card)?,
                card,
                load: 0,
                reserved: 0,
            });
        }
        if installed(conn, "hiai_tasks")? {
            // Project-local counters only. Never fetch task material, task
            // ids, interpersonal histories, prompts or token usage.
            let mut stmt = conn.prepare(
                "SELECT json_extract(data,'$.owner'),
                   CASE WHEN json_extract(data,'$.offer.expires_ms')>?2
                        THEN json_extract(data,'$.offer.to') END
                 FROM hiai_tasks WHERE grant_id=?1
                 AND json_extract(data,'$.state') IN ('blocked','ready','working','review')",
            )?;
            let mut rows = stmt.query(params![grant, at])?;
            while let Some(row) = rows.next()? {
                let owner: Pin = serde_json::from_str(row.get_ref(0)?.as_str()?)
                    .map_err(|_| anyhow::anyhow!("任务持有人记录无效"))?;
                if let Some(entry) = entries.iter_mut().find(|e| e.pin == owner) {
                    entry.load += 1;
                }
                if let Some(raw) = row.get::<_, Option<String>>(1)? {
                    let target: Pin = serde_json::from_str(&raw)
                        .map_err(|_| anyhow::anyhow!("移交预留记录无效"))?;
                    if let Some(entry) = entries.iter_mut().find(|e| e.pin == target && e.eligible)
                    {
                        entry.reserved += 1;
                    }
                }
            }
        }
        Ok(Self {
            entries,
            actor: me.clone(),
        })
    }
}

pub(super) fn save(
    conn: &Connection,
    grant: &str,
    actor: &Pin,
    entry: &mut Entry,
    (key, expected): (&str, u64),
    request: &Value,
    card: Card,
) -> Result<bool> {
    ensure!(!conn.is_autocommit(), "能力卡变更缺少事务");
    conn.execute_batch(SCHEMA)?;
    let digest = Sha256::digest(serde_json::to_vec(&(actor, &entry.pin, request))?).to_vec();
    let prior: Option<Vec<u8>> = conn
        .query_row(
            "SELECT digest FROM hiai_capability_keys WHERE grant_id=? AND actor=? AND op_key=?",
            params![grant, actor.role, key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(saved) = prior {
        ensure!(saved == digest, "该操作键已用于不同内容或绑定，请刷新");
        return Ok(true);
    }
    ensure!(
        expected == entry.version,
        "能力卡版本或角色绑定已变化，请刷新后确认"
    );
    let identity = seat(grant, &entry.pin)?;
    conn.execute(
        "INSERT INTO hiai_capabilities(seat,card) VALUES(?,?)
         ON CONFLICT(seat) DO UPDATE SET card=excluded.card",
        params![identity, serde_json::to_string(&card)?],
    )?;
    conn.execute(
        "INSERT INTO hiai_capability_keys(grant_id,actor,op_key,digest) VALUES(?,?,?,?)",
        params![grant, actor.role, key, digest],
    )?;
    entry.version = version(&identity, &card)?;
    entry.card = card;
    Ok(false)
}
