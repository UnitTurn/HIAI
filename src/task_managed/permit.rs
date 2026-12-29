//! The task outbox is in an editable checkout. A pending row alone therefore
//! cannot authorize a provider call. Issue an independent, one-use receipt
//! from the authenticated task writer and spend it before calling the host.
use super::Job;
use crate::{
    global::{self, Profile},
    store::now,
    tasks, team_registry,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use uuid::Uuid;

const DAY_MS: i64 = 86_400_000;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    per_task: Option<i64>,
    per_tree: Option<i64>,
    per_project_24h: Option<i64>,
}

struct Limits {
    task: i64,
    tree: i64,
    project: i64,
}

impl Limits {
    const DEFAULT: Self = Self {
        task: 6,
        tree: 24,
        project: 64,
    };

    fn load() -> Result<Self> {
        let profile = Profile::discover()?;
        let path = profile.user_files().join("task-limits.toml");
        global::check_existing(profile.user_files(), true)?;
        global::check_existing(&path, false)?;
        if !path.try_exists()? {
            return Ok(Self::DEFAULT);
        }
        let bytes = global::small(&path, 4096).context("托管限额配置不可读或过大")?;
        let raw: Config =
            toml::from_str(std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}'))?;
        ensure!(
            raw.per_task.is_some() || raw.per_tree.is_some() || raw.per_project_24h.is_some(),
            "托管限额配置不能为空"
        );
        let limit = Self {
            task: raw.per_task.unwrap_or(Self::DEFAULT.task),
            tree: raw.per_tree.unwrap_or(Self::DEFAULT.tree),
            project: raw.per_project_24h.unwrap_or(Self::DEFAULT.project),
        };
        ensure!(
            (0..=64).contains(&limit.task)
                && (0..=1024).contains(&limit.tree)
                && (0..=4096).contains(&limit.project),
            "托管限额设置超出有效范围"
        );
        Ok(limit)
    }
}

fn ledger(grant: &str, issue: bool) -> Result<Connection> {
    let profile = Profile::discover()?;
    let dir = profile.user_files();
    global::check_existing(dir, true)?;
    let id = Uuid::parse_str(grant)?;
    ensure!(!id.is_nil() && id.to_string() == grant, "项目登记无效");
    let name = format!("tasks-{id}.sqlite3");
    let path = dir.join(&name);
    for suffix in ["", "-journal", "-wal", "-shm"] {
        global::check_existing(&dir.join(format!("{name}{suffix}")), false)?;
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if issue {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let c = Connection::open_with_flags(path, flags)?;
    c.busy_timeout(Duration::from_secs(2))?;
    c.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    if issue {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS permits(
                id TEXT PRIMARY KEY, digest BLOB NOT NULL,
                tree TEXT NOT NULL, task TEXT NOT NULL, used_ms INTEGER
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS tree_used ON permits(tree,used_ms);
             CREATE INDEX IF NOT EXISTS task_used ON permits(task,used_ms);
             CREATE INDEX IF NOT EXISTS daily_used ON permits(used_ms);",
        )?;
    }
    Ok(c)
}

/// Include the published spec and exact binding, not just their user-facing
/// role names. The private input representation never goes into a prompt.
pub(super) fn fingerprint(conn: &Connection, job: &Job) -> Result<(String, Vec<u8>)> {
    let (root, spec): (String, String) = conn.query_row(
        "SELECT root,spec FROM hiai_team_runtime WHERE singleton=1 AND revision=?",
        [&job.revision],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let root = Path::new(&root);
    let profile = Profile::discover()?;
    ensure!(
        profile.checked_root(root)? == root
            && profile.registered_id(root).as_deref() == Some(&job.grant)
            && Path::new(conn.path().context("任务库缺少路径")?).canonicalize()?
                == root.join(".hiai/mail.sqlite3").canonicalize()?,
        "项目登记不匹配"
    );
    let binding = team_registry::by_peer(conn, job.peer)?.context("托管成员不存在")?;
    ensure!(
        binding.active
            && binding.member.role == job.role
            && binding.member.harness == job.peer.host
            && binding.member.provision == team_registry::Provision::Managed
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM hiai_team_owned WHERE address=? AND role=?)",
                params![job.peer.to_string(), job.role],
                |r| r.get::<_, bool>(0),
            )?,
        "托管角色尚未发布"
    );
    let (tree, input) = tasks::managed_input(conn, &job.grant, &job.task)?;
    let encoded = serde_json::to_vec(&(
        &job.id,
        &job.grant,
        &job.task,
        job.version,
        &job.role,
        &job.revision,
        binding,
        spec,
        &tree,
        input,
    ))?;
    Ok((tree, Sha256::digest(encoded).to_vec()))
}

pub(super) fn issue(conn: &Connection, job: &Job) -> Result<()> {
    let (tree, digest) = fingerprint(conn, job)?;
    // A rollback can leave an inert receipt; its random id never appears in
    // the committed outbox. No user text, addresses or tokens are retained.
    ledger(&job.grant, true)?.execute(
        "INSERT INTO permits(id,digest,tree,task) VALUES(?,?,?,?)",
        params![job.id, digest, tree, job.task],
    )?;
    Ok(())
}

/// The debit survives a crash, a lost reply and rollback of the checkout.
/// Never hold the private writer lock while opening the project database.
/// A denial returns the status to publish and retires the unused permit.
pub(super) fn spend(job: &Job, tree: &str, digest: &[u8]) -> Result<Option<&'static str>> {
    let mut c = ledger(&job.grant, false)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let stamp = now();
    let authorized: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM permits WHERE id=?1 AND digest=?2 AND tree=?3
            AND task=?4 AND used_ms IS NULL)",
        params![job.id, digest, tree, job.task],
        |r| r.get(0),
    )?;
    ensure!(authorized, "托管许可不匹配或已使用");
    let reason = match Limits::load() {
        Err(_) => Some("config"),
        Ok(limits) if limits.task == 0 || limits.tree == 0 || limits.project == 0 => Some("paused"),
        Ok(limits) => (tx.execute(
            "UPDATE permits SET used_ms=?1
         WHERE id=?2 AND digest=?3 AND tree=?4 AND task=?5 AND used_ms IS NULL
         AND (SELECT count(*) FROM permits WHERE task=?5 AND used_ms IS NOT NULL) < ?6
         AND (SELECT count(*) FROM permits WHERE tree=?4 AND used_ms IS NOT NULL) < ?7
         AND (SELECT count(*) FROM permits WHERE used_ms>=?8) < ?9",
            params![
                stamp,
                job.id,
                digest,
                tree,
                job.task,
                limits.task,
                limits.tree,
                stamp - DAY_MS,
                limits.project
            ],
        )? == 0)
            .then_some("budget"),
    };
    if reason.is_some() {
        // Do not let a reset of the project outbox resurrect a denied event
        // when the rolling daily window later advances.
        tx.execute(
            "DELETE FROM permits WHERE id=? AND used_ms IS NULL",
            [&job.id],
        )?;
    }
    tx.commit()?;
    Ok(reason)
}
