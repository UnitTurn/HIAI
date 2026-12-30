//! Shared task entry point for the CLI and authenticated workbench.
use crate::identity::{Host, Peer};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

mod command;
mod coord;
mod coord_command;
mod notices;
#[cfg(test)]
mod tests;
mod worker;
pub(crate) use command::{TaskCommand, parse as parse_request};
pub(crate) use coord::{coordinate, enqueue_coord};
pub(crate) use coord_command::{CoordCommand, MemoryCommand};
pub(crate) use notices::{admit, admit_batch, current_message, is_notice, preview, receipt};
pub(crate) use worker::Signals;

pub(crate) fn execute(root: &Path, actor: Option<Peer>, request: Value) -> Result<Value> {
    let profile = crate::global::Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("任务仅供已登记的本机项目使用")?;
    let write = !matches!(request["op"].as_str(), Some("list" | "mine" | "show"));
    let transfer = matches!(request["op"].as_str(), Some("accept" | "takeover"));
    let mut result = crate::tasks::run(&root, actor, request)?;
    if transfer
        && let Some(id) = result["task"]["id"].as_str()
        && Uuid::parse_str(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
    {
        result["context_command"] = json!(format!("task context {id}"));
    }
    Ok(after_commit(&root, &grant, write, result))
}

fn after_commit(root: &Path, grant: &str, write: bool, mut result: Value) -> Value {
    let mut ids = result
        .as_object_mut()
        .and_then(|obj| obj.remove("notice_ids"))
        .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        .unwrap_or_default();
    // The task transaction has committed. No delivery outcome can roll it
    // back or turn an acknowledged task change into a failed API request.
    let mut incomplete = false;
    if write && result["duplicate"] == true && ids.is_empty() {
        match notices::replay_ids(root, grant, &result) {
            Ok(found) => ids = found,
            Err(_) => incomplete = true,
        }
    }
    let (notices, failed) = if write {
        deliver(root, grant, &ids)
    } else {
        (vec![], false)
    };
    incomplete |= failed;
    notices::Channel::Task.publish(&mut result, notices, incomplete);
    if crate::task_managed::annotate(root, &mut result).is_err() {
        result["managed_warning"] = json!("暂时无法查看托管处理状态");
    }
    result
}

fn deliver(root: &Path, grant: &str, ids: &[String]) -> (Vec<Value>, bool) {
    if ids.is_empty() {
        return (vec![], false);
    }
    let incomplete = if crate::daemon::handles_tasks() {
        worker::pulse(root);
        false
    } else {
        // There is no worker to pick up a seventeenth intent in foreground
        // mode. Finish this finite list without waiting for another command.
        let mut failed = false;
        for page in ids.chunks(crate::direct::MAX_ITEMS) {
            failed |= !matches!(notices::drain(root, grant, Some(page)), Ok(false));
        }
        failed
    };
    match notices::summary(root, grant, ids) {
        Ok(items) => {
            let missing = items.len() != ids.len();
            (items, incomplete || missing)
        }
        Err(_) => (vec![], true),
    }
}

pub(crate) fn discussion_notices(root: &Path, grant: &str, ids: &[String], result: &mut Value) {
    let (items, incomplete) = deliver(root, grant, ids);
    notices::Channel::Discussion.publish(result, items, incomplete);
}

/// Separate phase names keep a pre-0.9.1 task worker from taking a
/// discussion notice as a task. Both changes belong to the same transaction.
pub(crate) fn enqueue_discussion(
    conn: &Connection,
    grant: &str,
    room: &str,
    version: i64,
    role: &str,
    to: Peer,
    binding: &str,
) -> Result<String> {
    let id = enqueue(conn, grant, room, version, role, to, binding)?;
    ensure!(
        conn.execute(
            "UPDATE hiai_task_notices SET phase='discuss_pending'
        WHERE message_id=? AND phase='pending'",
            [&id]
        )? == 1,
        "讨论通知已被登记"
    );
    Ok(id)
}

// Business commits and transport receipts are independent. All outboxes
// use this projection; only the recovery instructions and public fields vary.
impl notices::Channel {
    fn publish(self, result: &mut Value, mut items: Vec<Value>, mut incomplete: bool) {
        let (mut uncertain, mut failed, mut deferred) = (false, false, false);
        for item in &mut items {
            let s = crate::delivery::status::get(item["status"].as_str().unwrap_or_default());
            uncertain |= s.code == "delivery_unknown";
            failed |= s.phase == "failed";
            deferred |= s.deferred;
            incomplete |= s.code == "unknown";
            // Never forward an arbitrary code or unrelated task identifiers.
            if self == Self::Task {
                item["status"] = json!(s.code);
            } else {
                *item = json!({"role":item["role"],"status":s.code});
            }
        }
        result["notifications"] = Value::Array(items);
        let reason = match (uncertain, failed) {
            (true, true) => "有通知投递失败，另有通知送达未确认。未确认的通知不会自动重投。",
            (true, false) => "有通知送达未确认，宿主可能已收到，不会自动重投该通知。",
            (false, true) => "有通知投递失败，接收方可能尚未获知。",
            _ if deferred => "有原会话暂未唤醒，请接收方主动核对。",
            _ if incomplete => "部分通知状态暂不可用。",
            _ => return,
        };
        let (subject, check) = match self {
            Self::Task => ("任务变更", "hiai task mine 和 hiai task show <ID>"),
            Self::Discussion => ("征询", "hiai discuss list 和 hiai discuss read <ID>"),
            Self::Coordination => (
                "协作变更",
                "hiai coord reports <任务ID> 或 hiai task context <任务ID>",
            ),
        };
        result["notification_warning"] = json!(format!(
            "{subject}已提交。{reason}请勿重复提交。请用 hiai daemon status 检查新版后台是否运行，接收方可在原会话用 {check} 核对。"
        ));
    }
}

/// Stage only identifiers under the task writer's transaction. No host side
/// effects until the caller commits the task, history and idempotency record.
pub(crate) fn enqueue(
    conn: &Connection,
    grant: &str,
    task_id: &str,
    version: i64,
    role: &str,
    to: Peer,
    binding: &str,
) -> Result<String> {
    ensure!(!conn.is_autocommit(), "任务通知必须与任务一起登记");
    ensure!(
        matches!(to.host, Host::Codex | Host::Agy)
            && !to.id.is_nil()
            && version > 0
            && !role.is_empty()
            && [grant, task_id, binding]
                .iter()
                .all(|id| Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == *id)),
        "任务通知的登记、绑定或目标无效"
    );
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_task_notices(
            grant_id TEXT NOT NULL, task_id TEXT NOT NULL, version INTEGER NOT NULL,
            role TEXT NOT NULL, dest TEXT NOT NULL, binding TEXT NOT NULL,
            message_id TEXT NOT NULL UNIQUE, phase TEXT NOT NULL, created INTEGER NOT NULL,
            PRIMARY KEY(grant_id,task_id,version,dest)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS hiai_action_pending ON hiai_task_notices(created,message_id)
        WHERE phase IN ('pending','discuss_pending','coord_pending');",
    )?;
    conn.execute(
        "INSERT INTO hiai_task_notices(grant_id,task_id,version,role,dest,binding,message_id,phase,created)
         VALUES(?,?,?,?,?,?,?,'pending',?) ON CONFLICT(grant_id,task_id,version,dest) DO NOTHING",
        params![grant,task_id,version,role,to.to_string(),binding,Uuid::new_v4().to_string(),crate::store::now()],
    )?;
    Ok(conn.query_row(
        "SELECT message_id FROM hiai_task_notices WHERE grant_id=? AND task_id=? AND version=?
         AND dest=? AND role=? AND binding=?",
        params![grant, task_id, version, to.to_string(), role, binding],
        |r| r.get(0),
    )?)
}
