//! One authenticated message view for read, inbox, ask replies and
//! interruptions. Prepared delivery metadata is distinct from a receipt.
use crate::{
    delivery::status as routes,
    global::Profile,
    identity::Peer,
    store::{Message, Store},
    transport,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

pub(super) fn view(db: &Store, who: Peer, row: &Message) -> Result<Value> {
    ensure!(row.to == who.to_string(), "只能读取本人的收件箱");
    if row.read_ms.is_none() {
        db.mark_read(who, &row.id)?;
    }
    let mut entry = received_view(db, who, row, true)?;
    let _ = crate::direct::annotate(db, std::slice::from_mut(&mut entry));
    Ok(entry)
}

// Publish native-role events only after the acknowledgement has committed.
fn received_view(db: &Store, who: Peer, row: &Message, read: bool) -> Result<Value> {
    ensure!(row.to == who.to_string(), "只能读取本人的收件箱");
    let fresh = db.get(who, &row.id)?;
    let mut v = serde_json::to_value(&fresh)?;
    v["route"] = json!(routes::code(&fresh.route));
    if let Some(member) = crate::native_roles::active_member(db, who)? {
        v["recipient_role"] = json!(member);
        if read && row.read_ms.is_none() {
            let _ = crate::team::emit(db, "received", Some(&member.role), "原会话已签收");
        }
    }
    if !crate::task_io::receipt(db, &fresh.id, who, &mut v)?
        && fresh.reply_id.is_none()
        && !fresh.silent
    {
        v["reply_command"] = json!(format!(
            "{} reply {} -",
            transport::cli(&db.root, who)?,
            row.id
        ));
    }
    if read {
        v["acknowledged"] = json!(true);
    }
    Ok(v)
}
// Unlike the legacy mailbox viewer, an ID-only acknowledgement must be
// attributed to the exact original desktop assignment, including its epoch.
pub(crate) fn acknowledge(
    root: &Path,
    actor: (Option<Peer>, String, Option<String>),
    id: Uuid,
) -> Result<Value> {
    use rusqlite::OptionalExtension;
    let (Some(peer), grant, Some(binding)) = actor else {
        anyhow::bail!("请在本人已绑定的原会话签收")
    };
    let root = Profile::discover()?.checked_root(root)?;
    let _enrollment = crate::global::enrollment_lock(&root)?;
    let db = Store::open_registered(&root)?;
    let id = id.to_string();
    let tx =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    ensure!(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_direct_targets')",
        [],|r|r.get::<_,bool>(0))?,"旧收件箱缺少投递快照，旧消息请用 read");
    let previous = tx
        .query_row(
            "SELECT m.read_at FROM messages m JOIN hiai_direct_targets d ON d.message_id=m.id
         WHERE m.id=? AND m.dest=? AND d.grant_id=? AND d.binding=?",
            rusqlite::params![id, peer.to_string(), grant, binding],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .context("无法确认该条消息的原会话绑定，旧消息请用 read")?;
    crate::direct::check_reply(&db, &id, peer).context("消息绑定已变化，不能直接签收")?;
    let read = if let Some(at) = previous {
        at
    } else {
        db.mark_read(peer, &id)?;
        tx.query_row("SELECT read_at FROM messages WHERE id=?", [&id], |r| {
            r.get(0)
        })?
    };
    tx.commit()?;
    drop(_enrollment);
    if previous.is_none() {
        db.traffic_changed();
        if let Ok(Some(member)) = crate::native_roles::active_member(&db, peer) {
            let _ = crate::team::emit(&db, "received", Some(&member.role), "原会话已签收");
        }
    }
    Ok(json!({"id":id,"acknowledged":true,"read_ms":read,"duplicate":previous.is_some()}))
}

pub(crate) fn read(db: &Store, who: Peer, id: Uuid) -> Result<Value> {
    view(db, who, &db.get(who, &id.to_string())?)
}

pub(crate) fn status(db: &Store, who: Peer, id: Uuid) -> Result<Value> {
    let m = db.get(who, &id.to_string())?;
    let mut view = json!({"id":m.id,"to":m.to,"sender":m.sender,"route":routes::code(&m.route),"noticed_ms":m.noticed_ms,
        "read_ms":m.read_ms,"reply_id":m.reply_id,"kind":m.kind,"silent":m.silent});
    let _ = crate::direct::annotate(db, std::slice::from_mut(&mut view));
    Ok(view)
}

pub(crate) fn inbox(
    db: &mut Store,
    me: Peer,
    peek: bool,
    all: bool,
    only: &[Uuid],
    silent: bool,
) -> Result<Value> {
    let rows = if silent {
        db.silent_inbox(me, peek)?
    } else if peek {
        db.inbox(me, all)?
    } else {
        db.accept_inbox(me, all, only)?
    };
    let mut msgs = rows
        .iter()
        .map(|m| received_view(db, me, m, !peek))
        .collect::<Result<Vec<_>>>()?;
    let _ = crate::direct::annotate(db, &mut msgs);
    Ok(json!({"messages":msgs}))
}
