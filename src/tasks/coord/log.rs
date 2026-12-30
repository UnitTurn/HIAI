//! Append-only, project-scoped revisions. Events and object cursors share
//! the same monotonically increasing position even within one millisecond.
use super::*;
use sha2::{Digest, Sha256};

const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS hiai_coord_log(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, grant_id TEXT NOT NULL,
    family TEXT NOT NULL, item TEXT NOT NULL, task_id TEXT,
    revision INTEGER NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL,
    at_ms INTEGER NOT NULL, doc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS hiai_coord_order ON hiai_coord_log(grant_id,seq);
CREATE INDEX IF NOT EXISTS hiai_coord_item ON hiai_coord_log(grant_id,family,item,seq);
CREATE INDEX IF NOT EXISTS hiai_coord_scope ON hiai_coord_log(grant_id,family,task_id,seq);
CREATE UNIQUE INDEX IF NOT EXISTS hiai_coord_revision ON hiai_coord_log(grant_id,family,item,revision) WHERE family<>'task';
CREATE TABLE IF NOT EXISTS hiai_coord_keys(
    grant_id TEXT NOT NULL, role TEXT NOT NULL, op_key TEXT NOT NULL,
    digest BLOB NOT NULL, item TEXT NOT NULL,
    PRIMARY KEY(grant_id,role,op_key)
) WITHOUT ROWID;";

pub(super) fn installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_coord_log')",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn init(db: &Connection) -> Result<()> {
    ensure!(!db.is_autocommit(), "协作写入需要任务事务");
    db.execute_batch(SCHEMA)?;
    Ok(())
}

pub(in crate::tasks) fn task_changes(db: &Connection, grant: &str, flow: &Flow<'_>) -> Result<()> {
    init(db)?;
    for event in &flow.changes {
        let i = flow.find(&event.id).context("任务事件缺少关联项")?;
        let t = &flow.items[i];
        let mut recipients = vec![&t.owner, flow.reviewer(i)];
        if let Some(offer) = flow.pending(i) {
            recipients.push(&offer.to);
        }
        db.execute(
            "INSERT INTO hiai_coord_log(grant_id,family,item,task_id,revision,kind,actor,at_ms,doc)
            VALUES(?1,'task',?2,?2,?3,?4,?5,?6,?7)",
            params![
                grant,
                t.id,
                t.version,
                format!("task.{}", event.kind),
                event.actor,
                flow.at,
                serde_json::to_string(&recipients)?
            ],
        )?;
    }
    Ok(())
}

pub(super) struct Row {
    pub seq: i64,
    pub family: String,
    pub id: String,
    pub task: Option<String>,
    pub version: i64,
    pub kind: String,
    pub actor: String,
    pub at: i64,
    pub doc: String,
}

impl Row {
    pub fn decode<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_str(&self.doc).map_err(|_| anyhow::anyhow!("协作记录格式异常"))
    }
}

fn decode(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        seq: r.get(0)?,
        family: r.get(1)?,
        id: r.get(2)?,
        task: r.get(3)?,
        version: r.get(4)?,
        kind: r.get(5)?,
        actor: r.get(6)?,
        at: r.get(7)?,
        doc: r.get(8)?,
    })
}

const COLUMNS: &str =
    "SELECT seq,family,item,task_id,revision,kind,actor,at_ms,doc FROM hiai_coord_log AS l";

impl Session<'_> {
    pub fn head(&self, family: &str, id: &str) -> Result<Row> {
        ensure!(self.installed, "记录不存在或当前绑定无权访问");
        self.db
            .query_row(
                &format!(
                    "{COLUMNS} WHERE grant_id=? AND family=? AND item=? ORDER BY seq DESC LIMIT 1"
                ),
                params![self.grant, family, id],
                decode,
            )
            .optional()?
            .context("记录不存在或当前绑定无权访问")
    }

    /// Stream without retaining unrelated results. A head query suppresses
    /// superseded text before filtering, so a search cannot resurrect it.
    pub fn walk(
        &self,
        family: Option<&str>,
        id: Option<&str>,
        after: i64,
        heads: bool,
        mut visit: impl FnMut(Row) -> Result<bool>,
    ) -> Result<()> {
        if !self.installed {
            return Ok(());
        }
        let latest = if heads {
            "AND NOT EXISTS(SELECT 1 FROM hiai_coord_log n WHERE n.grant_id=l.grant_id
               AND n.family=l.family AND n.item=l.item AND n.seq>l.seq)"
        } else {
            ""
        };
        let sql = format!(
            "{COLUMNS} WHERE l.grant_id=?1 AND l.seq>?2 AND (?3 IS NULL OR l.family=?3)
            AND (?4 IS NULL OR l.item=?4) {latest} ORDER BY l.seq"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let mut rows = stmt.query(params![self.grant, after, family, id])?;
        while let Some(row) = rows.next()? {
            if !visit(decode(row)?)? {
                break;
            }
        }
        Ok(())
    }

    pub fn append(
        &self,
        family: &str,
        id: &str,
        task: Option<&str>,
        version: i64,
        kind: &str,
        doc: &impl Serialize,
    ) -> Result<Row> {
        let data = serde_json::to_string(doc)?;
        self.db.execute(
            "INSERT INTO hiai_coord_log(grant_id,family,item,task_id,revision,kind,actor,at_ms,doc)
            VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                self.grant,
                family,
                id,
                task,
                version,
                kind,
                self.flow.me.role,
                self.flow.at,
                data
            ],
        )?;
        self.head(family, id)
    }

    pub fn replay(&self, req: &Query<'_>, key: &str) -> Result<Option<String>> {
        let prior = self
            .db
            .query_row(
                "SELECT digest,item FROM hiai_coord_keys WHERE grant_id=? AND role=? AND op_key=?",
                params![self.grant, self.flow.me.role, key],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((saved, id)) = prior else {
            return Ok(None);
        };
        ensure!(
            saved == self.digest(req)?,
            "该操作键已用于不同内容或其他绑定"
        );
        Ok(Some(id))
    }

    fn digest(&self, req: &Query<'_>) -> Result<Vec<u8>> {
        Ok(Sha256::digest(serde_json::to_vec(&(&self.flow.me, req.value))?).to_vec())
    }
    pub fn save_key(&self, req: &Query<'_>, key: &str, id: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO hiai_coord_keys(grant_id,role,op_key,digest,item) VALUES(?,?,?,?,?)",
            params![self.grant, self.flow.me.role, key, self.digest(req)?, id],
        )?;
        Ok(())
    }
}
