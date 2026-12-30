//! Managed execution is explicit. All original-session notifications, including
//! replies and business outboxes, use the same native delivery engine.
mod native;
pub(crate) mod status;
use crate::{
    identity::{Host, Peer},
    native_roles, providers,
    store::{Message, Outgoing, Store, now},
    team::{self, Exchange},
    team_registry as roster, transport,
};
use anyhow::{Context, Result, ensure};
pub(crate) use native::{Origin, native, settle};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    process::{Command, Stdio},
    time::Duration,
};

/// Serialize admission before inserting any message. The project gate blocks
/// roster changes, and the durable queued/running check covers the process handoff.
pub fn admit(
    db: &Store,
    peer: Peer,
    no_push: bool,
) -> Result<Option<(std::fs::File, std::fs::File)>> {
    if !team::managed(db, peer)? {
        return Ok(None);
    }
    ensure!(!no_push, "托管角色不支持 --no-push。请直接发送或使用 ask");
    let gate = team::gate(&db.root, false)?;
    let (_, rev) = team::checked(db, peer)?.context("角色不存在")?;
    let path = db
        .root
        .join(".hiai")
        .join(format!("submit-{}.lock", peer.slug()));
    ensure!(!path.is_symlink(), "投递锁不能是链接");
    let guard = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    guard
        .try_lock()
        .context("该角色忙碌，本次消息未入库，请稍后再发")?;
    let busy: bool = db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_jobs j JOIN messages m ON m.id=j.message_id
         WHERE j.revision=? AND m.dest=? AND j.phase IN ('queued','running'))",
        params![rev, peer.to_string()],
        |row| row.get(0),
    )?;
    ensure!(
        !busy,
        "该角色已有未完成任务，本次消息未发送。若上次进程意外退出，请在确认后重新握手"
    );
    Ok(Some((gate, guard)))
}

fn reserve(db: &Store, msg: &Message, revision: &str) -> Result<()> {
    // Acquire the writer before reading the revision. Two concurrent readers
    // cannot both upgrade a stale WAL snapshot to a writer.
    let tx =
        rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Immediate)?;
    let ready = team::raw_revision(db)?.is_some_and(|(r, _)| r == revision);
    ensure!(ready, "名单已换代，未投递");
    ensure!(
        tx.execute(
            "UPDATE messages SET notice_at=?,route='team_queued' WHERE id=? AND route='stored'
         AND notice_at IS NULL AND read_at IS NULL",
            params![now(), msg.id],
        )? == 1,
        "任务已处理或已保留通知，未重新投递"
    );
    tx.execute(
        "INSERT INTO hiai_team_jobs(message_id,revision,phase,updated_ms) VALUES(?,?,'queued',?)",
        params![msg.id, revision, now()],
    )?;
    tx.commit()?;
    Ok(())
}

/// Only a caller repeating the exact same keyed message can finish an
/// interrupted admission. No native notice or existing job is ever replayed.
/// The caller already holds the per-role slot and shared roster gate.
pub(crate) fn unsubmitted(db: &Store, m: &Message, to: Peer) -> Result<bool> {
    if m.silent
        || m.route != "stored"
        || m.noticed_ms.is_some()
        || m.read_ms.is_some()
        || m.reply_id.is_some()
        || m.reply_to.is_some()
        || !crate::intent::installed(&db.conn)?
        || !team::managed(db, to)?
    {
        return Ok(false);
    }
    let Some((binding, revision)) = team::checked(db, to)? else {
        return Ok(false);
    };
    let no_job: bool = db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages m JOIN hiai_message_kinds k ON k.message_id=m.id
           JOIN hiai_team_runtime t ON t.singleton=1 AND t.revision=?2 AND t.published_ms<m.created
           WHERE m.id=?1 AND m.route='stored' AND m.notice_at IS NULL AND m.read_at IS NULL
           AND m.request_key IS NOT NULL AND k.silent=0 AND k.recipient_role=?3
           AND NOT EXISTS(SELECT 1 FROM hiai_team_jobs j WHERE j.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM messages reply WHERE reply.parent=m.id))",
        params![m.id, revision, binding.member.role],
        |r| r.get(0),
    )?;
    Ok(no_job && !crate::stats::recorded(&db.conn, &m.id)?)
}

fn failure(db: &Store, id: &str, cause: &str) -> Result<()> {
    let detail = cause.chars().take(280).collect::<String>();
    let tx = db.conn.unchecked_transaction()?;
    if tx.execute("UPDATE hiai_team_jobs SET phase='failed',error=?,updated_ms=? WHERE message_id=? AND phase IN ('queued','running')",
        params![detail,now(),id])?==1{
        tx.execute("UPDATE messages SET route='team_failed' WHERE id=?",[id])?;
    }
    tx.commit()?;
    team::emit(db, "message_failed", None, &detail)
}

fn execute(db: &mut Store, id: &str, wait: Duration, send: &Exchange) -> Result<Message> {
    let _gate = team::gate(&db.root, false)?;
    let (address,rev):(String,String)=db.conn.query_row(
        "SELECT m.dest,j.revision FROM hiai_team_jobs j JOIN messages m ON m.id=j.message_id WHERE j.message_id=? AND j.phase='running'",
        [id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.context("消息已处理或不存在")?;
    let peer: Peer = address.parse()?;
    let (binding, current) = team::checked(db, peer)?.context("目标不在团队中")?;
    ensure!(current == rev, "工作期间团队已换代，拒绝投递到旧会话");
    let m = db.get(peer, id)?;
    ensure!(!m.silent, "静默消息不创建托管任务");
    ensure!(m.reply_id.is_none(), "消息已有回信");
    let member = &binding.member;
    let src: Peer = m.sender.parse()?;
    let from = native_roles::active_member(db, src)?
        .map(|m| m.role)
        .or(roster::by_peer(&db.conn, src)?
            .filter(|b| b.active)
            .map(|b| b.member.role))
        .unwrap_or_else(|| {
            if src.host == Host::Operator {
                "operator".to_string()
            } else {
                src.host.as_str().to_string()
            }
        });
    let payload = json!({"role":member.role,"title":member.title,"duties":member.instructions,"from":from,"kind":m.kind,"message":m.body});
    let prompt = format!(
        "HIAI team conversation. Keep your assigned role. Reply directly to the message below in its language. Answer only from the provided materials, without executing tools or claiming to have done external work. No shell, no external actions or delegation. Limit response to 3000 characters.\n{payload}"
    );
    db.conn
        .execute("UPDATE messages SET route='team_running' WHERE id=?", [id])?;
    team::emit(db, "working", Some(&member.role), "正在处理消息")?;
    let reply = crate::stats::track(
        db,
        &member.role,
        peer.host,
        crate::stats::Purpose::Message(id),
        || {
            let (respondent, reply) = send(&db.root, peer.host, Some(peer), &prompt, wait)?;
            ensure!(respondent == peer, "收到的回复来自不同会话，已拒绝");
            ensure!(
                !reply.trim().is_empty() && reply.len() <= 16384,
                "空回复或回复超过 16 KiB，未截断或冒充完成"
            );
            Ok(reply)
        },
    )?;
    ensure!(
        team::require_active(db)?.1 == rev,
        "配置已变化，未提交旧回复"
    );
    let (answer, _) = db.record(Outgoing {
        from: peer,
        to: src,
        body: &reply,
        parent: Some(id),
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    let tx = db.conn.unchecked_transaction()?;
    tx.execute("UPDATE messages SET route='team_replied' WHERE id=?", [id])?;
    tx.execute(
        "UPDATE hiai_team_jobs SET phase='done',updated_ms=? WHERE message_id=?",
        params![now(), id],
    )?;
    tx.commit()?;
    // A reply never recursively invokes a managed peer. The relay command explicitly
    // forwards a bounded pair of messages and always terminates.
    if roster::by_peer(&db.conn, src)?.is_none() {
        let _ = native(db, &answer, false, Origin::Mailbox);
    } else {
        db.mark_read(src, &answer.id)?;
    }
    team::emit(db, "answered", Some(&member.role), "已回复")?;
    Ok(answer)
}

pub fn run(db: &mut Store, id: &str, timeout: Duration) -> Result<Message> {
    let claimed=db.conn.execute("UPDATE hiai_team_jobs SET phase='running',updated_ms=? WHERE message_id=? AND phase='queued'",params![now(),id])?;
    ensure!(claimed == 1, "该任务已由另一个进程接收");
    let r = execute(db, id, timeout, &providers::exchange);
    if let Err(e) = &r {
        failure(db, id, &e.to_string())?
    }
    r
}

/// Non-blocking sends run once, with a compare-and-set job claim. No background
/// scanner and no replay after a crash or an uncertain response.
fn spawn_once(db: &Store, id: &str) -> Result<()> {
    let mut child = Command::new(std::env::current_exe()?);
    // The worker processes the stored job, never the sender's identity.
    transport::isolate_codex(&mut child);
    child
        .current_dir(&db.root)
        .arg("--project")
        .arg(&db.root)
        .args(["deliver", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        transport::private_stdio_pipes()?;
        child.creation_flags(0x08000000);
    }
    let mut child = child.spawn().context("无法启动单次投递进程")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// A native recipient can reply to a managed author's forwarded text.
// The answer goes back to the mailbox, not into a recursive model turn.
pub fn relay_receipt(db: &Store, to: Peer, parent: Option<&str>) -> Result<bool> {
    let Some(id) = parent else { return Ok(false) };
    if !team::managed(db, to)? || !team::present(&db.conn)? {
        return Ok(false);
    }
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_team_relays r JOIN messages m ON r.message_id=m.id WHERE m.id=? AND m.sender=?)",
        params![id,to.to_string()],|r|r.get(0))?)
}

pub fn dispatch(
    db: &mut Store,
    m: &Message,
    no_push: bool,
    timeout: Duration,
) -> Result<(&'static str, Option<String>)> {
    let to: Peer = m.to.parse()?;
    if m.silent {
        // The mailbox row and its no-notify reservation are already durable.
        // Only refresh the local workbench, never wake a host or an ask waiter.
        team::pulse(db);
        return Ok(("silent", None));
    }
    if relay_receipt(db, to, m.reply_to.as_deref())? {
        db.conn.execute(
            "UPDATE messages SET route='team_receipt',read_at=? WHERE id=?",
            params![now(), m.id],
        )?;
        team::emit(db, "answered", None, "已收到原会话对转交消息的答复")?;
        return Ok(("team_receipt", None));
    }
    if let Some((b, revision)) = team::checked(db, to)? {
        ensure!(!no_push, "托管角色不支持 --no-push");
        reserve(db, m, &revision)?;
        team::emit(db, "sent", Some(&b.member.role), "已发送消息")?;
        if timeout.is_zero() {
            if let Err(e) = spawn_once(db, &m.id) {
                failure(db, &m.id, &e.to_string())?;
                return Ok(("team_failed", Some(e.to_string())));
            }
            Ok(("team_queued", None))
        } else {
            match run(db, &m.id, timeout) {
                Ok(_) => Ok(("team_replied", None)),
                Err(e) => Ok(("team_failed", Some(e.to_string()))),
            }
        }
    } else {
        let result = native(db, m, no_push, Origin::Mailbox)?;
        if let Some(dest) = native_roles::active_member(db, to)? {
            team::emit(db, "sent", Some(&dest.role), "已写入原会话收件箱")?;
        } else if let Some(src) = native_roles::active_member(db, m.sender.parse()?)? {
            team::emit(db, "answered", Some(&src.role), "已收到原会话消息")?;
        }
        Ok(result)
    }
}

/// User-authorized role-to-role relay. The first native session generates the
/// actual text. Neither console users nor other roles can forge the first author.
pub fn relay(
    db: &mut Store,
    who: Peer,
    from: &str,
    to: &str,
    task: &str,
    timeout: Duration,
    key: Option<&str>,
) -> Result<Value> {
    let _gate = team::gate(&db.root, false)?;
    let author = team::lookup(db, from)?;
    let receiver = team::lookup(db, to)?;
    ensure!(
        author != receiver && who != author && who != receiver,
        "转交需要两个不同的成员和独立发起人"
    );
    ensure!(
        !task.trim().is_empty() && task.len() <= 12000,
        "任务不能为空或超过 12,000 字节"
    );
    let _first_slot = admit(db, author, false)?;
    let _second_slot = admit(db, receiver, false)?;
    let (_, rev) = team::require_active(db)?;
    let request =
        format!("请准备一段直接交给团队成员 {to} 的内容，只输出要转交的正文。任务如下\n{task}");
    let original = if team::managed(db, author)? {
        let (first, fresh) = db.record(Outgoing {
            from: who,
            to: author,
            body: &request,
            parent: None,
            request_key: key,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        if !fresh {
            return Ok(
                json!({"duplicate":true,"id":first.id,"route":status::code(&first.route),"state":"already_submitted"}),
            );
        }
        reserve(db, &first, &rev)?;
        run(db, &first.id, timeout)?
    } else {
        // Request a real reply from the original host and correlate it by ID.
        // Never resume or synthesize a reply on behalf of a native member.
        let asked = crate::mailbox::send(
            db,
            who,
            author,
            crate::mailbox::Text {
                text: request,
                key: key.map(str::to_owned),
                no_push: false,
                ..Default::default()
            },
            None,
            timeout.as_secs().max(1),
            None,
        )?;
        if asked["duplicate"] == true {
            return Ok(json!({"duplicate":true,"id":asked["id"],"state":"already_submitted"}));
        }
        ensure!(
            asked["state"] == "replied",
            "尚未收到原会话的起草回复，未转交。请求已保留，请勿重复发送"
        );
        let answer = db.get(
            who,
            asked["reply"]["id"]
                .as_str()
                .context("缺少原会话答复编号")?,
        )?;
        ensure!(
            answer.sender == author.to_string()
                && answer.reply_to.as_deref() == asked["id"].as_str(),
            "起草答复与原会话不符"
        );
        answer
    };
    db.mark_read(who, &original.id)?;
    ensure!(
        team::require_active(db)?.1 == rev,
        "团队已变化，未向旧角色转交"
    );
    let (forward, _) = db.record(Outgoing {
        from: author,
        to: receiver,
        body: &original.body,
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    db.conn.execute(
        "INSERT INTO hiai_team_relays(message_id,initiator) VALUES(?,?)",
        params![forward.id, who.to_string()],
    )?;
    team::emit(db, "relay", Some(to), &format!("收到 {from} 的转交"))?;
    if !team::managed(db, receiver)? {
        let (route, warning) = native(db, &forward, false, Origin::Mailbox)?;
        return Ok(
            json!({"state":"forwarded","native":true,"from":from,"to":to,
            "source_message":original.id,"message_id":forward.id,"forwarded":original.body,
            "route":status::code(route),"warning":warning}),
        );
    }
    reserve(db, &forward, &rev)?;
    let response = run(db, &forward.id, timeout)?;
    Ok(
        json!({"from":from,"to":to,"source_message":original.id,"message_id":forward.id,"reply_id":response.id,"forwarded":original.body,"answer":response.body}),
    )
}
