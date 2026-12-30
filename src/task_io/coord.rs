//! Coordination reads have no notification side effects. Only the domain
//! transaction can authorize a report notice and return its internal ID.
use super::{deliver, enqueue, notices};
use crate::{global::Profile, identity::Peer, projects::Library, store::Store, tasks};
use anyhow::{Context, Result, ensure};
use notify::{EventKind, RecursiveMode, Watcher};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

pub(crate) fn enqueue_coord(
    conn: &Connection,
    grant: &str,
    report_id: &str,
    version: i64,
    role: &str,
    to: Peer,
    binding: &str,
) -> Result<String> {
    let id = enqueue(conn, grant, report_id, version, role, to, binding)?;
    ensure!(
        conn.execute(
            "UPDATE hiai_task_notices SET phase='coord_pending'
        WHERE message_id=? AND phase='pending'",
            [&id]
        )? == 1
            || conn.query_row(
                "SELECT phase IN ('coord_pending','coord_done','coord_stale')
             FROM hiai_task_notices WHERE message_id=?",
                [&id],
                |row| row.get::<_, bool>(0)
            )?,
        "汇报通知与其他记录冲突"
    );
    Ok(id)
}

pub(crate) fn coordinate(root: &Path, actor: Option<Peer>, mut request: Value) -> Result<Value> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("分层协作仅限已登记的本机项目")?;
    ensure!(
        Library::new(None)?.resolve(&grant)? == root,
        "项目登记已变化"
    );
    let op = request["op"].as_str().context("缺少协作操作")?;
    let answer = op == "answer";
    let notify = answer
        || (op == "report" && matches!(request["kind"].as_str(), Some("blocker" | "decision")));
    let events = op == "events";
    let wait = match request.as_object_mut().and_then(|o| o.remove("wait")) {
        Some(v) if events => v
            .as_u64()
            .filter(|n| *n <= 3600)
            .context("wait 必须是 0 到 3600 的整数秒")?,
        Some(_) => anyhow::bail!("仅 events 支持 wait"),
        None => 0,
    };
    let mut result = if wait > 0 {
        wait_events(&root, &grant, actor, request, wait)?
    } else {
        tasks::coord::run(&root, actor, request)?
    };
    let mut ids = result
        .as_object_mut()
        .and_then(|o| o.remove("notice_ids"))
        .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        .unwrap_or_default();
    if notify {
        let mut incomplete = false;
        // Replay returns the current report head. A repeated question must
        // never trigger delivery of a later answer in the opposite direction.
        let report = &result["report"];
        let own_head = if answer {
            report["state"] == "answered" && report["to"] == result["actor"]
        } else {
            report["state"] == "open" && report["author"] == result["actor"]
        };
        if result["duplicate"] == true && ids.is_empty() && own_head {
            match notices::replay_coord(&root, &grant, &result["report"]) {
                Ok(pending) => ids = pending,
                Err(_) => incomplete = true,
            }
        }
        let (items, failed) = deliver(&root, &grant, &ids);
        if items.iter().any(|n| n["status"] == "delivery_unknown") {
            result["notification_warning"] = json!(
                "协作变更已提交，通知送达未确认，不会自动重投。接收方可用 hiai coord reports <任务ID> 或 hiai task context <任务ID> 核对。"
            );
        } else if incomplete
            || failed
            || items.iter().any(|n| {
                matches!(
                    n["status"].as_str(),
                    Some("push_failed" | "wake_attention" | "wake_deferred" | "stored_offline")
                )
            })
        {
            result["notification_warning"] = json!(
                "协作变更已提交，部分通知暂不可用。请检查新版后台并由接收方核对任务，请勿重复提交。"
            );
        }
        result["notifications"] = Value::Array(
            items
                .iter()
                .map(|n| json!({"role":n["role"],"status":n["status"]}))
                .collect(),
        );
    }
    Ok(result)
}

// A filesystem event is only a hint to reread durable, authorized events.
// Nothing from a watcher supplies a path or a new identity to the query.
fn wait_events(
    root: &Path,
    grant: &str,
    actor: Option<Peer>,
    request: Value,
    seconds: u64,
) -> Result<Value> {
    let library = Library::new(None)?;
    let snapshot = || {
        ensure!(
            library.resolve(grant)? == root,
            "项目登记已变化，请重新连接"
        );
        let db = Store::inspect(root)?;
        let tx = db.conn.unchecked_transaction()?;
        let seat = tasks::roster::Roster::load(&db)?.actor(&db, actor, None)?;
        tx.commit()?;
        Ok::<_, anyhow::Error>(seat)
    };
    let original = snapshot()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let (tx, rx) = mpsc::sync_channel(1);
    let marker = format!("{grant}.json");
    let mut watcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Ok(e) if matches!(e.kind, EventKind::Access(_)) => (),
            Ok(e)
                if e.need_rescan()
                    || e.paths.is_empty()
                    || e.paths.iter().any(|p| {
                        p.ends_with("team.pulse")
                            || p.ends_with("team.toml")
                            || p.ends_with("global-id")
                            || p.ends_with(&marker)
                            || (p.ends_with(".hiai")
                                && matches!(
                                    e.kind,
                                    EventKind::Remove(_)
                                        | EventKind::Modify(notify::event::ModifyKind::Name(_))
                                ))
                            || p.ends_with("grants.pulse")
                    }) =>
            {
                let _ = tx.try_send(true);
            }
            Err(_) => {
                let _ = tx.try_send(false);
            }
            _ => (),
        })
        .map_err(|_| anyhow::anyhow!("无法订阅本机协作事件"))?;
    for path in [
        root.join(".hiai"),
        root.to_owned(),
        Profile::discover()?.grants(),
    ] {
        watcher
            .watch(&path, RecursiveMode::NonRecursive)
            .map_err(|_| anyhow::anyhow!("协作事件订阅失败，请保留原游标重新连接"))?;
    }
    // Subscribe before the initial read. The last read also closes the
    // commit/timeout race without a repeating timer or a held transaction.
    loop {
        let last = Instant::now() >= deadline;
        ensure!(snapshot()? == original, "角色绑定已变化，请重新连接");
        let mut page = tasks::coord::run(root, actor, request.clone())?;
        ensure!(snapshot()? == original, "角色绑定已变化，请重新连接");
        let empty = page["events"]
            .as_array()
            .context("事件响应无效")?
            .is_empty();
        if !empty || page["has_more"] == true || last {
            page["timed_out"] = json!(empty && last);
            return Ok(page);
        }
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(true) | Err(RecvTimeoutError::Timeout) => (),
            Ok(false) | Err(RecvTimeoutError::Disconnected) => {
                anyhow::bail!("事件监听中断，请保留原游标重新连接")
            }
        }
    }
}
