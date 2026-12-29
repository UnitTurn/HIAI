//! Bounded, text-only task decisions on a published managed session.
//! Ordinary messages and provider history never enter this path.
mod decision;
mod permit;
#[cfg(test)]
mod tests;

use crate::{
    delivery,
    global::Profile,
    identity::{Host, Peer},
    providers, stats,
    store::{Store, now},
    tasks, team,
};
use anyhow::{Context, Result, ensure};
use decision::{Reply, Turn, allowed};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone)]
struct Job {
    id: String,
    grant: String,
    task: String,
    version: i64,
    role: String,
    peer: Peer,
    revision: String,
}

fn installed(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_managed_tasks')",
        [], |r| r.get(0),
    )?)
}

/// Only the authenticated task writer calls this, after persisting all
/// changes to the tree. Never issue permits on reads, expiry sweeps or replay.
pub(crate) fn enqueue(
    conn: &Connection,
    grant: &str,
    task_id: &str,
    version: i64,
    role: &str,
    to: Peer,
    revision: &str,
) -> Result<()> {
    ensure!(
        !conn.is_autocommit()
            && matches!(to.host, Host::Codex | Host::AgyCli)
            && !to.id.is_nil()
            && version > 0
            && !role.is_empty()
            && [grant, task_id, revision]
                .iter()
                .all(|id| Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == *id)),
        "托管任务登记参数无效"
    );
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_managed_tasks(
            id TEXT PRIMARY KEY, grant_id TEXT NOT NULL, task_id TEXT NOT NULL,
            version INTEGER NOT NULL, role TEXT NOT NULL, dest TEXT NOT NULL,
            revision TEXT NOT NULL, phase TEXT NOT NULL, updated_ms INTEGER NOT NULL,
            UNIQUE(grant_id,task_id,version,dest)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS hiai_managed_pending ON hiai_managed_tasks(grant_id,updated_ms)
            WHERE phase='pending';",
    )?;
    let job = Job {
        id: Uuid::new_v4().to_string(),
        grant: grant.into(),
        task: task_id.into(),
        version,
        role: role.into(),
        peer: to,
        revision: revision.into(),
    };
    if conn.execute(
        "INSERT INTO hiai_managed_tasks(id,grant_id,task_id,version,role,dest,revision,phase,updated_ms)
         VALUES(?,?,?,?,?,?,?,'pending',?) ON CONFLICT(grant_id,task_id,version,dest) DO NOTHING",
        params![job.id,grant,task_id,version,role,to.to_string(),revision,now()],
    )? == 1 {
        permit::issue(conn, &job)?;
    }
    Ok(())
}

impl Job {
    fn call(&self, root: &Path, request: Value) -> Result<Value> {
        let response = tasks::run_managed(root, self.peer, &self.grant, &self.revision, request)?;
        ensure!(
            response["actor"] == self.role && response["duplicate"] != true,
            "托管身份或操作已变化"
        );
        Ok(response)
    }

    fn current(&self, db: &Store, digest: &[u8]) -> Result<()> {
        ensure!(
            permit::fingerprint(&db.conn, self)?.1 == digest,
            "授权材料已变化"
        );
        let (b, rev) = team::checked(db, self.peer)?.context("缺少已发布托管绑定")?;
        ensure!(
            rev == self.revision && b.member.role == self.role,
            "托管角色已换代"
        );
        self.running(db)
    }

    fn running(&self, db: &Store) -> Result<()> {
        let active: bool = db.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_managed_tasks WHERE id=? AND grant_id=?
             AND task_id=? AND version=? AND role=? AND dest=? AND revision=? AND phase='running')",
            params![
                self.id,
                self.grant,
                self.task,
                self.version,
                self.role,
                self.peer.to_string(),
                self.revision
            ],
            |r| r.get(0),
        )?;
        ensure!(active, "托管事件已失效");
        Ok(())
    }

    fn write(&self, root: &Path, view: &Value, mut action: Value) -> Result<Value> {
        let task = &view["task"];
        let op = action["op"].as_str().context("缺少动作")?;
        ensure!(
            task["id"] == self.task && task["stale"] == false && allowed(task, op),
            "当前角色不能执行该动作"
        );
        action["key"] = json!(format!("managed.{}.{op}", self.id));
        action["id"] = json!(self.task);
        action["version"] = task["version"].clone();
        self.call(root, action)
    }

    fn apply(&self, root: &Path, mut view: Value, actions: Vec<Value>) -> Result<()> {
        // Start is a deterministic prerequisite. An invitation needs an
        // explicit accept first. Every step uses the core's fresh allowlist
        // and the exact version returned by the preceding transaction.
        for action in actions {
            if view["task"]["state"] == "ready"
                && matches!(action["op"].as_str(), Some("submit" | "plan" | "delegate"))
            {
                view = self.write(root, &view, json!({"op":"start"}))?;
            }
            view = self.write(root, &view, action)?;
        }
        Ok(())
    }
}

type Confirm = Box<dyn FnOnce(Peer) -> Result<()> + Send>;
type Exchange<'a> = dyn FnOnce(&Path, Peer, &str, Confirm) -> Result<(Peer, String)> + 'a;

fn execute(
    db: &Store,
    job: &Job,
    exchange: Box<Exchange<'_>>,
    phase: &mut &'static str,
) -> Result<()> {
    *phase = "stale";
    let (binding, rev) = team::checked(db, job.peer)?.context("目标不是托管角色")?;
    ensure!(
        rev == job.revision && binding.member.role == job.role,
        "托管角色已换代"
    );
    *phase = "busy";
    let _slot = delivery::admit(db, job.peer, false)?.context("托管会话不可用")?;
    // The public, filtered view and the underlying signed material must
    // describe the same database state. Release the SQLite writer before
    // any model I/O so cancellation and operator recovery remain available.
    let snapshot =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    *phase = "stale";
    let (tree, digest) = permit::fingerprint(&db.conn, job)?;
    job.running(db)?;
    let show = || job.call(&db.root, json!({"op":"show","id":job.task}));
    let view = show()?;
    let turn = Turn::prepare(job, &binding.member, &view)?;
    let deadline = view["task"]["handoff"]["expires_ms"].as_i64();
    ensure!(
        deadline.is_none_or(|expires| expires > now()),
        "移交邀请已过期"
    );
    *phase = "unauthorized";
    if let Some(reason) = permit::spend(job, &tree, &digest)? {
        *phase = reason;
        return Ok(());
    }
    snapshot.commit()?;
    // Locking and usage accounting follow managed delivery. The only live
    // provider is the already bound native session, never a coordinator.
    *phase = "provider";
    let confirmed = Arc::new(AtomicBool::new(false));
    let check = confirmed.clone();
    let pinned = job.clone();
    let root = db.root.clone();
    let saved = digest.clone();
    let callback: Confirm = Box::new(move |actual| {
        ensure!(actual == pinned.peer, "宿主会话不匹配");
        ensure!(
            deadline.is_none_or(|expires| expires > now()),
            "移交邀请已过期"
        );
        pinned.current(&Store::open_registered(&root)?, &saved)?;
        check.store(true, Ordering::Release);
        Ok(())
    });
    let reply = stats::track(
        db,
        &job.role,
        job.peer.host,
        stats::Purpose::Message(&job.id),
        || {
            let (peer, reply) = exchange(&db.root, job.peer, &turn.prompt, callback)?;
            ensure!(
                peer == job.peer && confirmed.load(Ordering::Acquire),
                "宿主未确认目标会话"
            );
            Ok(reply)
        },
    )?;
    *phase = "invalid";
    let decision = turn.decode(&reply)?;
    *phase = "stale";
    let fresh = show()?;
    job.current(db, &digest)?;
    ensure!(
        Turn::prepare(job, &binding.member, &fresh)?.prompt == turn.prompt,
        "任务权限或材料已变化"
    );
    let Reply::Actions(actions) = decision else {
        *phase = "blocked";
        return Ok(());
    };
    *phase = "refused";
    job.apply(&db.root, fresh, actions)?;
    *phase = "applied";
    Ok(())
}

/// One claimed event per pass. New work is driven by explicit team pulses;
/// a crashed worker's running row is never moved back into the queue.
pub(crate) fn pump(root: &Path) -> Result<()> {
    pump_with(
        root,
        Box::new(|root, peer, prompt, confirm| {
            providers::exchange_tracked(root, peer.host, Some(peer), prompt, TIMEOUT, confirm)
        }),
    )
}

fn pump_with(root: &Path, exchange: Box<Exchange<'_>>) -> Result<()> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let Some(grant) = profile.registered_id(&root) else {
        return Ok(());
    };
    let db = Store::open_registered(&root)?;
    if !installed(&db.conn)? {
        return Ok(());
    }
    let row = db
        .conn
        .query_row(
            "SELECT id,task_id,version,role,dest,revision FROM hiai_managed_tasks
         WHERE grant_id=? AND phase='pending' ORDER BY updated_ms,id LIMIT 1",
            [&grant],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, task, version, role, dest, revision)) = row else {
        return Ok(());
    };
    let claimed = db.conn.execute(
        "UPDATE hiai_managed_tasks SET phase='running',updated_ms=?
         WHERE id=? AND grant_id=? AND task_id=? AND version=? AND role=? AND dest=?
         AND revision=? AND phase='pending'",
        params![now(), id, grant, task, version, role, dest, revision],
    )?;
    if claimed == 0 {
        return Ok(());
    }
    let mut phase = "stale";
    if let Ok(peer) = dest.parse::<Peer>() {
        let job = Job {
            id: id.clone(),
            grant,
            task,
            version,
            role,
            peer,
            revision,
        };
        // Persist only a bounded stage code, never provider text or local
        // errors, even when a malformed reply fails validation.
        let _ = execute(&db, &job, exchange, &mut phase);
    }
    db.conn.execute(
        "UPDATE hiai_managed_tasks SET phase=?,updated_ms=? WHERE id=? AND phase='running'",
        params![phase, now(), id],
    )?;
    team::pulse(&db);
    Ok(())
}

fn status(phase: &str, stamp: i64) -> (&'static str, &'static str) {
    match phase {
        "pending" => ("pending", "等待后台处理，未启动后台时请启动 HIAI 后台"),
        "running" if now().saturating_sub(stamp) <= 180_000 => ("running", "托管角色处理中"),
        "applied" => ("applied", "已按托管角色的决定更新任务"),
        "stale" => ("stale", "任务材料、登记或权限已变化，请核实后接管"),
        "budget" => ("failed", "达到托管调用上限，请由操作员接管并改派原生角色"),
        "paused" => (
            "failed",
            "本机已暂停托管调用，请接管并改派原生角色，或调整 task-limits.toml 后显式改派",
        ),
        "config" => (
            "failed",
            "本机 task-limits.toml 无效，未调用。请修复限额后显式改派，或改派原生角色",
        ),
        "busy" => ("failed", "托管角色忙碌或不可用，未调用，请接管或改派"),
        "unauthorized" => ("failed", "本次许可缺失、失效或已消费，未重发，请核实后接管"),
        "provider" => ("failed", "宿主未确认有效结果，未重发，请核实后接管"),
        "blocked" => (
            "failed",
            "托管角色报告工作受阻，需要人工处理。任务状态未变，请核实后接管或改派",
        ),
        "invalid" => ("failed", "托管回复格式或动作无效，未重发，请接管或改派"),
        "refused" => ("failed", "任务拒绝了托管动作，请核实最新状态后接管"),
        _ => ("unknown", "托管结果未确认，未自动重发，请核实后接管"),
    }
}

/// Annotate only tasks already visible to this caller. No new events or
/// writes on list/show, including after an interrupted or uncertain turn.
pub(crate) fn annotate(root: &Path, result: &mut Value) -> Result<()> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let Some(grant) = profile.registered_id(&root) else {
        return Ok(());
    };
    let db = Store::inspect(&root)?;
    if !installed(&db.conn)? {
        return Ok(());
    }
    let mut query = db.conn.prepare(
        "SELECT role,version,phase,updated_ms FROM hiai_managed_tasks
         WHERE grant_id=? AND task_id=? AND version<=? ORDER BY version DESC LIMIT 1",
    )?;
    let mut add = |task: &mut Value| -> Result<()> {
        if let (Some(id), Some(v)) = (task["id"].as_str(), task["version"].as_i64()) {
            let info = query
                .query_row(params![grant, id, v], |r| {
                    let phase: String = r.get(2)?;
                    let (status, detail) = status(&phase, r.get(3)?);
                    Ok(
                        json!({"role":r.get::<_,String>(0)?,"version":r.get::<_,i64>(1)?,
                    "status":status,"detail":detail}),
                    )
                })
                .optional()?;
            if let Some(info) = info {
                task["managed"] = info;
            }
        }
        Ok(())
    };
    if let Some(rows) = result["tasks"].as_array_mut() {
        for item in rows {
            add(item)?;
        }
    }
    if let Some(task) = result.get_mut("task") {
        add(task)?;
    }
    Ok(())
}
