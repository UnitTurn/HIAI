use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS hiai_tasks(
    grant_id TEXT NOT NULL, id TEXT NOT NULL, root_id TEXT NOT NULL,
    data TEXT NOT NULL, PRIMARY KEY(grant_id,id)
);
CREATE INDEX IF NOT EXISTS hiai_tasks_root ON hiai_tasks(grant_id,root_id);
CREATE TABLE IF NOT EXISTS hiai_task_events(
    id INTEGER PRIMARY KEY, grant_id TEXT NOT NULL, root_id TEXT NOT NULL,
    task_id TEXT NOT NULL, at_ms INTEGER NOT NULL, actor TEXT NOT NULL,
    kind TEXT NOT NULL, detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS hiai_task_history ON hiai_task_events(grant_id,root_id,id);
CREATE TABLE IF NOT EXISTS hiai_task_keys(
    grant_id TEXT NOT NULL, role TEXT NOT NULL, operation_key TEXT NOT NULL,
    fingerprint BLOB NOT NULL, task_id TEXT NOT NULL, PRIMARY KEY(grant_id,role,operation_key)
) WITHOUT ROWID;";

pub(super) fn installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_tasks')",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn load(db: &Connection, grant: &str, id: Option<&str>) -> Result<Vec<Task>> {
    if !installed(db)? {
        return Ok(vec![]);
    }
    let mut stmt = db.prepare(if id.is_some() {
        "SELECT id,root_id,data FROM hiai_tasks WHERE grant_id=?1
         AND root_id=(SELECT root_id FROM hiai_tasks WHERE grant_id=?1 AND id=?2) ORDER BY rowid"
    } else {
        "SELECT id,root_id,data FROM hiai_tasks WHERE grant_id=?1 AND ?2 IS NULL ORDER BY rowid"
    })?;
    decode_tasks(stmt.query(params![grant, id])?)
}

/// Only the task and its ancestors can affect the current reviewer or
/// handoff. Keep all work descriptions, results and offers' text in SQLite.
pub(super) fn blocker_chain(db: &Connection, grant: &str, id: &str) -> Result<Vec<Task>> {
    let mut stmt = db.prepare(
        "WITH RECURSIVE chain(id,root_id,data,n) AS (
            SELECT id,root_id,data,1 FROM hiai_tasks WHERE grant_id=?1 AND id=?2
            UNION ALL
            SELECT p.id,p.root_id,p.data,c.n+1 FROM chain c JOIN hiai_tasks p
              ON p.grant_id=?1 AND p.id=json_extract(c.data,'$.parent')
             AND p.root_id=c.root_id WHERE c.n<8
         )
         SELECT id,root_id,json_object(
            'id',json_extract(data,'$.id'),'root',json_extract(data,'$.root'),
            'parent',json_extract(data,'$.parent'),'depth',json_extract(data,'$.depth'),
            'state',json_extract(data,'$.state'),'version',json_extract(data,'$.version'),
            'owner',json_extract(data,'$.owner'),'creator',json_extract(data,'$.creator'),
            'sponsor',json_extract(data,'$.sponsor'),
            'offer',json_replace(json_extract(data,'$.offer'),'$.reason','','$.context',''),
            'former',json_array(),'attention',json_array(),'deps',json_array(),
            'created',0,'updated',0,'title','','context','','criteria','')
         FROM chain ORDER BY n DESC",
    )?;
    decode_tasks(stmt.query(params![grant, id])?)
}

fn decode_tasks(mut rows: rusqlite::Rows<'_>) -> Result<Vec<Task>> {
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let t: Task = serde_json::from_str(row.get_ref(2)?.as_str()?)
            .map_err(|_| anyhow::anyhow!("任务记录格式无效"))?;
        ensure!(
            t.id == row.get_ref(0)?.as_str()?
                && t.root == row.get_ref(1)?.as_str()?
                && (1..=8).contains(&t.depth)
                && (1..=MAX_VERSION).contains(&t.version)
                && (t.parent.is_none() == (t.root == t.id)),
            "任务记录边界异常"
        );
        if let Some(parent) = t.parent.as_ref() {
            ensure!(
                items
                    .iter()
                    .any(|p: &Task| p.id == *parent && p.root == t.root && p.depth + 1 == t.depth),
                "任务父级记录异常"
            );
        }
        items.push(t);
    }
    Ok(items)
}

fn history(db: &Connection, grant: &str, root: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT id,task_id,at_ms,actor,kind,detail FROM hiai_task_events
         WHERE grant_id=? AND root_id=? ORDER BY id",
    )?;
    Ok(stmt
        .query_map([grant, root], |r| {
            Ok(json!({
                "id":r.get::<_,i64>(0)?,"task_id":r.get::<_,String>(1)?,
                "at_ms":r.get::<_,i64>(2)?,"actor":r.get::<_,String>(3)?,
                "kind":r.get::<_,String>(4)?,"detail":r.get::<_,String>(5)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

// A terminal task has exactly one approval. Missing or ambiguous evidence
// stays unknown, never inferred from the current parent, sponsor or title.
pub(super) fn approvals(
    db: &Connection,
    grant: &str,
    done: &[&str],
    detail: Option<&[Value]>,
) -> Result<HashMap<String, Option<String>>> {
    let mut result = HashMap::new();
    if done.is_empty() {
        return Ok(result);
    }
    let mut record = |id: &str, actor: &str| {
        result
            .entry(id.to_owned())
            .and_modify(|v| *v = None)
            .or_insert_with(|| Some(actor.to_owned()));
    };
    if let Some(events) = detail {
        // The authorized tree history is already present for show and writes.
        for event in events.iter().filter(|e| e["kind"] == "approve") {
            if let (Some(id), Some(actor)) = (event["task_id"].as_str(), event["actor"].as_str()) {
                record(id, actor);
            }
        }
    } else {
        // Lists fetch only the two fields for visible completed tasks, in
        // the same read transaction. Never load history details on this path.
        let mut stmt = db.prepare(
            "SELECT e.task_id,e.actor FROM hiai_task_events e
             JOIN hiai_tasks t ON t.grant_id=e.grant_id AND t.id=e.task_id AND t.root_id=e.root_id
             WHERE e.grant_id=? AND e.kind='approve'
               AND e.task_id IN (SELECT value FROM json_each(?))",
        )?;
        let mut rows = stmt.query(params![grant, serde_json::to_string(done)?])?;
        while let Some(row) = rows.next()? {
            record(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?);
        }
    }
    Ok(result)
}

pub(super) fn managed_input(db: &Connection, grant: &str, id: &str) -> Result<(String, Value)> {
    let items = load(db, grant, Some(id))?;
    let t = items
        .iter()
        .find(|t| t.id == id)
        .context("任务已不在本项目")?;
    let children = items
        .iter()
        .filter(|c| c.parent.as_deref() == Some(id))
        .map(|c| {
            if c.state.closed() {
                json!(c)
            } else {
                // An in-flight handoff can only see that there is outstanding
                // work. Ordinary progress must not invalidate its invitation.
                json!({"id":c.id,"open":true})
            }
        })
        .collect::<Vec<_>>();
    let dependencies = items
        .iter()
        .filter(|c| t.deps.contains(&c.id))
        .collect::<Vec<_>>();
    // The parent can transfer control while a child's implementation
    // permit is queued. Its reviewer is an input only at review time.
    let reviewer = (t.state == State::Review).then(|| {
        t.parent
            .as_ref()
            .and_then(|p| items.iter().find(|x| &x.id == p))
            .map_or(&t.sponsor, |parent| &parent.owner)
    });
    Ok((
        t.root.clone(),
        json!({"task":t,"reviewer":reviewer,"children":children,"dependencies":dependencies}),
    ))
}

fn persist(db: &Connection, grant: &str, flow: &Flow<'_>, root: &str) -> Result<Vec<String>> {
    for &index in &flow.dirty {
        let task = &flow.items[index];
        db.execute(
            "INSERT INTO hiai_tasks(grant_id,id,root_id,data) VALUES(?,?,?,?)
           ON CONFLICT(grant_id,id) DO UPDATE SET data=excluded.data",
            params![grant, task.id, task.root, serde_json::to_string(task)?],
        )?;
    }
    for e in &flow.changes {
        db.execute(
            "INSERT INTO hiai_task_events(grant_id,root_id,task_id,at_ms,actor,kind,detail)
            VALUES(?,?,?,?,?,?,?)",
            params![grant, root, e.id, flow.at, e.actor, e.kind, e.detail],
        )?;
    }
    super::coord::task_changes(db, grant, flow)?;
    // All related rows are stable before a managed permit snapshots them.
    let mut ids = Vec::new();
    for &index in &flow.dirty {
        let t = &flow.items[index];
        for target in &t.attention {
            let to: Peer = target.address.parse()?;
            if target.managed {
                crate::task_managed::enqueue(
                    db,
                    grant,
                    &t.id,
                    t.version,
                    &target.role,
                    to,
                    &target.binding,
                )?;
            } else {
                ids.push(crate::task_io::enqueue(
                    db,
                    grant,
                    &t.id,
                    t.version,
                    &target.role,
                    to,
                    &target.binding,
                )?);
            }
        }
    }
    Ok(ids)
}

pub(super) fn dispatch(
    db: &Connection,
    grant: &str,
    team: &Roster,
    me: Pin,
    req: &Request<'_>,
    at: i64,
) -> Result<(Value, bool)> {
    let mut target = req.id.clone();
    let mut duplicate = false;
    let mut digest = Vec::new();
    if let Some(key) = req.key {
        ensure!(!db.is_autocommit(), "任务写入缺少事务");
        db.execute_batch(SCHEMA)?;
        digest = Sha256::digest(serde_json::to_vec(&(&me, req.value))?).to_vec();
        let prior=db.query_row(
            "SELECT fingerprint,task_id FROM hiai_task_keys WHERE grant_id=? AND role=? AND operation_key=?",
            params![grant,me.role,key],|r|Ok((r.get::<_,Vec<u8>>(0)?,r.get::<_,String>(1)?))
        ).optional()?;
        if let Some((saved, task_id)) = prior {
            ensure!(
                saved == digest,
                "操作键已用于其他请求或角色绑定，请勿重复使用"
            );
            duplicate = true;
            target = Some(task_id);
        }
    }
    let items = if req.op == "create" && !duplicate {
        vec![]
    } else {
        load(db, grant, target.as_deref())?
    };
    let mut flow = Flow::new(team, me, at, items);
    let selected = target
        .as_ref()
        .map(|id| flow.find(id).context("没有可访问的任务"))
        .transpose()?;
    let mut visible = HashSet::new();
    for (i, t) in flow.items.iter().enumerate() {
        if flow.involved(i) {
            visible.insert(t.root.clone());
        }
    }
    if let Some(i) = selected {
        if duplicate && !visible.contains(&flow.items[i].root) {
            // A decline can itself end the caller's access. Acknowledge the
            // committed key without exposing later work in the former tree.
            return Ok((
                json!({"actor":flow.me.role,"members":team.members(),
                "tasks":[],"events":[],"task":null,"duplicate":true,"notice_ids":[]}),
                false,
            ));
        }
        ensure!(visible.contains(&flow.items[i].root), "没有可访问的任务");
        if flow.me.managed {
            ensure!(flow.involved(i), "托管角色只能操作当前获准任务");
        }
    }
    let mut notice_ids = Vec::new();
    let selected = if let Some(key) = req.key
        && !duplicate
    {
        let i = flow.apply(req, db, grant)?;
        let t = &flow.items[i];
        db.execute(
            "INSERT INTO hiai_task_keys(grant_id,role,operation_key,fingerprint,task_id)
                     VALUES(?,?,?,?,?)",
            params![grant, flow.me.role, key, digest, t.id],
        )?;
        notice_ids = persist(db, grant, &flow, &t.root)?;
        Some(i)
    } else {
        selected
    };
    let indices: Vec<_> = (0..flow.items.len())
        .filter(|&i| {
            selected.is_some()
                || (visible.contains(&flow.items[i].root) && (req.op != "mine" || flow.mine(i)))
        })
        .collect();
    let events = if let Some(i) = selected {
        history(db, grant, &flow.items[i].root)?
    } else {
        vec![]
    };
    let done = indices
        .iter()
        .map(|&i| &flow.items[i])
        .filter(|t| t.state == State::Done)
        .map(|t| t.id.as_str())
        .collect::<Vec<_>>();
    let approved = approvals(db, grant, &done, selected.map(|_| events.as_slice()))?;
    let view = |i: usize| {
        flow.view(
            i,
            approved.get(&flow.items[i].id).and_then(Option::as_deref),
        )
    };
    let tasks = indices.into_iter().map(view).collect::<Vec<_>>();
    Ok((
        json!({
            "actor":flow.me.role,"members":team.members(),"tasks":tasks,
            "task":selected.map(view),"events":events,
            "notice_ids":notice_ids,"duplicate":duplicate
        }),
        !flow.dirty.is_empty(),
    ))
}
