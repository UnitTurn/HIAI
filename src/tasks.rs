//! Atomic task operations for one enrolled project. The caller establishes
//! the process identity. We resolve its published seat inside the transaction.
pub(crate) mod coord;
mod flow;
mod input;
pub(crate) mod roster;
mod storage;
#[cfg(test)]
mod tests;

use crate::{
    capabilities::{Pool, Selection},
    global::{self, Profile},
    identity::Peer,
    projects::Library,
    store::{Store, now},
    team,
};
use anyhow::{Context, Result, ensure};
use input::{Request, Step, text};
use roster::{Pin, Roster};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
};
use uuid::Uuid;

const MAX_VERSION: i64 = 9_007_199_254_740_991;
const MAX_TREE: usize = 128;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Blocked,
    Ready,
    Working,
    Review,
    Done,
    Cancelled,
}

impl State {
    fn closed(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Offer {
    to: Pin,
    reason: String,
    context: String,
    expires_ms: i64,
}

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    root: String,
    parent: Option<String>,
    depth: usize,
    title: String,
    context: String,
    criteria: String,
    // Preserve the serialized 0.9.0 task when selection was manual. This
    // also keeps outstanding managed permit fingerprints unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<Selection>,
    owner: Pin,
    creator: Pin,
    // Root reviewer only. Children always follow the current parent owner.
    sponsor: Pin,
    former: Vec<Pin>,
    state: State,
    version: i64,
    created: i64,
    updated: i64,
    deps: Vec<String>,
    result: Option<String>,
    evidence: Option<String>,
    feedback: Option<String>,
    feedback_kind: Option<String>,
    offer: Option<Offer>,
    // A delayed hint is valid for this exact version and seat only.
    attention: Vec<Pin>,
}

struct Event {
    id: String,
    actor: String,
    kind: String,
    detail: String,
}

struct Flow<'a> {
    team: &'a Roster,
    me: Pin,
    at: i64,
    items: Vec<Task>,
    dirty: BTreeSet<usize>,
    changes: Vec<Event>,
}

pub(crate) fn run(root: &Path, actor: Option<Peer>, request: Value) -> Result<Value> {
    execute(root, actor, None, request)
}

pub(crate) fn run_managed(
    root: &Path,
    actor: Peer,
    grant: &str,
    revision: &str,
    request: Value,
) -> Result<Value> {
    execute(root, Some(actor), Some((grant, revision)), request)
}

// A second client may be retrying the very operation in flight. Wait a
// bounded time for admission so it can see the committed idempotency row.
pub(crate) fn enrollment(root: &Path) -> Result<std::fs::File> {
    let start = std::time::Instant::now();
    loop {
        match global::enrollment_lock(root) {
            Err(e)
                if matches!(
                    e.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) && start.elapsed() < std::time::Duration::from_secs(3) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            value => return value,
        }
    }
}

fn execute(
    root: &Path,
    actor: Option<Peer>,
    managed: Option<(&str, &str)>,
    value: Value,
) -> Result<Value> {
    let request = Request::parse(&value)?;
    if managed.is_some() {
        ensure!(
            matches!(
                request.op,
                "show"
                    | "start"
                    | "submit"
                    | "delegate"
                    | "plan"
                    | "handoff"
                    | "accept"
                    | "decline"
                    | "approve"
                    | "rework"
            ),
            "托管执行器不允许此操作"
        );
    }
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("任务只限已登记的项目")?;
    let library = Library::new(None)?;
    ensure!(
        library.resolve(&grant)? == root && managed.is_none_or(|(g, _)| g == grant),
        "项目登记已变化"
    );
    let write = request.key.is_some();
    let enrollment = write.then(|| enrollment(&root)).transpose()?;
    let gate = write.then(|| team::gate(&root, false)).transpose()?;
    let db = if write {
        Store::open_registered(&root)?
    } else {
        Store::inspect(&root)?
    };
    let behavior = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, behavior)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let team = Roster::load(&db)?;
    let me = team.actor(&db, actor, managed.map(|(_, r)| r))?;
    let (view, changed) = storage::dispatch(&tx, &grant, &team, me, &request, now())?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    if changed {
        // A live AGY turn can expire, or an external edit can invalidate
        // team.toml, even though the SQLite writer lock is still held.
        team.actor(&db, actor, managed.map(|(_, r)| r))?;
        if matches!(
            request.op,
            "create" | "delegate" | "plan" | "handoff" | "accept" | "takeover"
        ) {
            ensure!(
                Roster::load(&db)? == team,
                "团队成员或能力声明已变化，请刷新"
            );
        } else {
            team::require_active(&db)?;
        }
    }
    tx.commit()?;
    drop(gate);
    drop(enrollment);
    if changed {
        team::pulse(&db);
    }
    Ok(view)
}

/// A discussion can point at a task but cannot grant access to it.
pub(crate) fn can_link(
    db: &Store,
    grant: &str,
    actor: Option<Peer>,
    task_id: &str,
) -> Result<bool> {
    input::id(task_id)?;
    ensure!(
        Library::new(None)?.resolve(grant)? == db.root,
        "项目登记已变化"
    );
    let team = Roster::load(db)?;
    let who = team.actor(db, actor, None)?;
    let items = storage::load(&db.conn, grant, Some(task_id))?;
    let flow = Flow::new(&team, who, now(), items);
    Ok(flow.find(task_id).is_some_and(|i| !flow.stale(i))
        && (0..flow.items.len()).any(|i| flow.involved(i)))
}

/// Private stable snapshot for a managed permit. Never serialize this
/// representation in CLI, HTTP, notifications, prompts or events.
pub(crate) fn managed_input(
    conn: &Connection,
    grant: &str,
    task_id: &str,
) -> Result<(String, Value)> {
    storage::managed_input(conn, grant, task_id)
}

/// Called from task_io's own snapshot. Do not acquire a lock, lazily create
/// tables, materialize a timeout, or enqueue a second notice here.
pub(crate) fn notice_current(
    db: &Store,
    task_id: &str,
    version: i64,
    role: &str,
    to: Peer,
) -> Result<bool> {
    let Some(grant) = Profile::discover()?.registered_id(&db.root) else {
        return Ok(false);
    };
    let team = Roster::load(db)?;
    let Some(target) = team
        .eligible()
        .find(|p| !p.managed && p.role == role && p.address == to.to_string())
    else {
        return Ok(false);
    };
    let items = storage::load(&db.conn, &grant, Some(task_id))?;
    let flow = Flow::new(&team, target.clone(), now(), items);
    let Some(index) = flow.find(task_id) else {
        return Ok(false);
    };
    let task = &flow.items[index];
    Ok(task.version == version
        && task.attention.contains(target)
        && !flow.stale(index)
        && (task.offer.is_none() || flow.pending(index).is_some())
        && flow.involved(index))
}
