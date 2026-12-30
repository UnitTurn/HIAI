//! Mailbox policy and submission shared by interactive, workbench, team
//! and background callers. Text is literal unless the caller explicitly
//! supplies a deferred input resolver. An input source is evaluated once.
use crate::{
    delivery::status as routes,
    events,
    identity::{Host, Origin, Peer},
    intent::Kind,
    store::{Outgoing, Store},
    transport,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

mod receipt;
#[cfg(test)]
mod tests;
use receipt::view;
pub(crate) use receipt::{acknowledge, inbox, read, status};

#[derive(Default)]
pub(crate) struct Text {
    pub(crate) text: String,
    pub(crate) key: Option<String>,
    pub(crate) no_push: bool,
    pub(crate) kind: Option<Kind>,
    pub(crate) silent: bool,
    pub(crate) notify: bool,
}

impl Text {
    /// A receipt or progress report cannot satisfy an outstanding question.
    /// Only a correlated, explicit reply has that effect.
    pub(crate) fn policy(&self, reply: bool) -> Result<(Kind, bool)> {
        if reply {
            ensure!(
                !self.silent && !self.notify && self.kind.is_none_or(|k| k == Kind::Result),
                "reply 是正式答复。仅报告进展或确认请使用 send --kind progress 或 ack"
            );
            return Ok((Kind::Result, false));
        }
        let kind = self
            .kind
            .unwrap_or(if self.silent { Kind::Info } else { Kind::Task });
        ensure!(
            !self.notify || (kind == Kind::Result && !self.silent && !self.no_push),
            "只有单独发送的 result 可以指定 --notify"
        );
        let passive = matches!(kind, Kind::Info | Kind::Progress | Kind::Ack)
            || (kind == Kind::Result && !self.notify);
        ensure!(
            !self.silent || passive,
            "任务、问题和告警需要通知。静默消息请使用 info、progress、ack 或 result"
        );
        Ok((kind, passive))
    }
}

pub(crate) fn addressed(
    db: &mut Store,
    origin: Origin,
    me: Peer,
    target: &str,
    msg: Text,
    seconds: u64,
    resolve: impl FnOnce(String) -> Result<String>,
) -> Result<Value> {
    if let Origin::Mixed { agy } = origin {
        ensure!(agy == me, "发信人必须匹配核实的桌面会话");
        let _gate = crate::team::gate(&db.root, false)?;
        let dest = db.verified_role(agy, target)?;
        return send_inner(
            db,
            agy,
            dest,
            msg,
            seconds,
            Submission::MixedRole(target),
            resolve,
        );
    }
    let _gate = role_gate(db, target)?;
    let dest = db.resolve(target, me)?;
    send_inner(
        db,
        me,
        dest,
        msg,
        seconds,
        Submission::Standard {
            parent: None,
            resume: None,
        },
        resolve,
    )
}

pub(crate) fn reply(
    db: &mut Store,
    who: Peer,
    id: Uuid,
    msg: Text,
    resume: Option<Uuid>,
    timeout: u64,
    resolve: impl FnOnce(String) -> Result<String>,
) -> Result<Value> {
    let row = db.get(who, &id.to_string())?;
    ensure!(row.to == who.to_string(), "只能回复发给本人的消息");
    ensure!(!row.silent, "静默通知没有待答问题。要发起新对话请使用 send");
    send_inner(
        db,
        who,
        row.sender.parse()?,
        msg,
        if resume.is_some() { timeout } else { 0 },
        Submission::Standard {
            parent: Some(row.id),
            resume,
        },
        resolve,
    )
}

/// Business callers always pass a literal body, including a single dash.
pub(crate) fn send(
    db: &mut Store,
    who: Peer,
    to: Peer,
    m: Text,
    parent: Option<String>,
    seconds: u64,
    resume: Option<Uuid>,
) -> Result<Value> {
    send_inner(
        db,
        who,
        to,
        m,
        seconds,
        Submission::Standard { parent, resume },
        Ok,
    )
}

/// A later failure cannot justify another submission of a committed ticket.
#[derive(Debug)]
pub(crate) struct EscalationCommitted;

impl std::fmt::Display for EscalationCommitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("升级告警已入库，待核对原回执")
    }
}

// The health runner pins its project before checking the original seats.
// Carry every source lock through insertion, never through host acknowledgement.
pub(crate) fn send_escalation(
    db: &mut Store,
    operator: Peer,
    to: Peer,
    body: String,
    key: String,
    enrollment: Vec<std::fs::File>,
) -> Result<Value> {
    ensure!(
        !enrollment.is_empty()
            && operator.host == Host::Operator
            && crate::team::operator_id(db)? == Some(operator)
            && matches!(to.host, Host::Codex | Host::Agy)
            && !crate::team::managed(db, to)?,
        "升级告警身份无效"
    );
    let message = Text {
        text: body,
        key: Some(key),
        kind: Some(Kind::Alert),
        ..Default::default()
    };
    send_inner(
        db,
        operator,
        to,
        message,
        0,
        Submission::Escalation(enrollment),
        Ok,
    )
}

// Only an authenticated mixed origin can enter the role-only path.
// No text field, key or previous receipt can confer that authority.
enum Submission<'a> {
    Standard {
        parent: Option<String>,
        resume: Option<Uuid>,
    },
    MixedRole(&'a str),
    Escalation(Vec<std::fs::File>),
}

fn send_inner(
    db: &mut Store,
    who: Peer,
    to: Peer,
    m: Text,
    seconds: u64,
    submission: Submission<'_>,
    resolve: impl FnOnce(String) -> Result<String>,
) -> Result<Value> {
    let (parent, resume, verified_role, enrollment) = match submission {
        Submission::Standard { parent, resume } => (parent, resume, None, None),
        Submission::MixedRole(role) => (None, None, Some(role), None),
        Submission::Escalation(guard) => (None, None, None, Some(guard)),
    };
    let (kind, silent) = m.policy(parent.is_some())?;
    ensure!(
        !silent || (seconds == 0 && resume.is_none()),
        "静默通知不能等待答复，请使用 send"
    );
    let _silent_gate = if silent && verified_role.is_none() && crate::team::present(&db.conn)? {
        Some(crate::team::gate(&db.root, false)?)
    } else {
        None
    };
    let _admission = if silent {
        // Never call a provider for a notice, even if a managed role is
        // busy. A retired, hidden or stale managed binding remains invalid.
        crate::team::checked(db, to)?;
        None
    } else if crate::delivery::relay_receipt(db, to, parent.as_deref())? {
        None
    } else {
        crate::delivery::admit(db, to, m.no_push)?
    };
    let body = resolve(m.text)?;
    let wait = Duration::from_secs(seconds);
    // Open the OS subscription before publishing the request. An early reply is already durable.
    let events = if seconds > 0 {
        Some(events::Events::subscribe(&db.root, who)?)
    } else {
        None
    };
    let started = Instant::now();
    let resume = resume.map(|id| db.get(who, &id.to_string())).transpose()?;
    if let Some(prev) = &resume {
        ensure!(
            prev.sender == who.to_string() && prev.to == to.to_string() && parent.is_some(),
            "原请求与当前同伴不匹配"
        );
    }
    let lease = if seconds > 0 {
        Some(events::Lease::acquire(&db.root, who)?)
    } else {
        None
    };
    // Bound pressure from competing writers without retrying a submission.
    // Host callbacks have separate, shorter budgets on their own connection.
    let escalation = enrollment.is_some();
    let normal_timeout = Duration::from_secs(10);
    // Do not hold the enrollment lock through SQLite's ordinary busy
    // timeout. Only the monitor can reschedule this pre-commit attempt.
    db.conn.busy_timeout(if escalation {
        Duration::ZERO
    } else {
        normal_timeout
    })?;
    let outgoing = Outgoing {
        from: who,
        to,
        body: &body,
        parent: parent.as_deref(),
        request_key: m.key.as_deref(),
        wait,
        lease: lease.as_ref(),
        resume: resume.as_ref().map(|p| p.id.as_str()),
    };
    // Resolving input may have blocked long enough for the proof to expire.
    // Recheck on the write transaction, without refreshing the sender.
    let (row, fresh) = match verified_role {
        Some(role) => db.record_verified(outgoing, kind, silent, role),
        None => db.record_classified(outgoing, kind, silent),
    }
    .context("消息入库失败")?;
    drop(enrollment);
    if escalation {
        db.conn
            .busy_timeout(normal_timeout)
            .context(EscalationCommitted)?;
    }
    let request = resume.as_ref().unwrap_or(&row);
    let recovered = !fresh
        && !escalation
        && !silent
        && m.key.is_some()
        && !m.no_push
        && parent.is_none()
        && crate::delivery::unsubmitted(db, &row, to)?;
    let (route, error) = if fresh || recovered {
        let outcome = crate::delivery::dispatch(db, &row, m.no_push, wait);
        if outcome.is_err()
            && let Some(l) = lease.as_ref()
        {
            let _ = db.release(l);
        }
        if escalation {
            outcome.context(EscalationCommitted)?
        } else {
            outcome
                .with_context(|| format!("消息 {} 已入库，投递结果未确认，请先查询状态", row.id))?
        }
    } else {
        (row.route.as_str(), None)
    };
    let route = routes::code(route);
    let mut result = json!({"id":row.id,"to":row.to,"sender":row.sender,"route":route,"duplicate":!fresh,
        "kind":row.kind,"silent":row.silent,"recovered":recovered});
    if let Some(err) = error {
        result["warning"] = json!(err)
    }
    if let Some(events) = events {
        let lease = lease.as_ref().context("等待租约初始化失败")?;
        let fail_fast = routes::fail_fast(route);
        eprintln!("HIAI waiting {} via {route}", request.id);
        let received = events.wait(if fail_fast { started } else { started + wait }, |last| {
            db.receive(who, request, lease, last)
        });
        if received.is_err() {
            db.release(lease)?
        }
        let response = received?;
        result["request_id"] = json!(request.id);
        result["elapsed_ms"] = json!(started.elapsed().as_millis());
        // A background recovery may have completed while ask was waiting.
        // Preserve the original disposition for diagnostics, but do not tell
        // the caller to keep waiting for a push that already succeeded.
        if route == "retry_pending"
            && let Ok(current) = db.get(who, &row.id)
            && current.route != route
        {
            result["initial_route"] = json!(route);
            result["route"] = json!(routes::code(&current.route));
            if let Some(obj) = result.as_object_mut() {
                obj.remove("warning");
            }
        }
        if let Some(reply) = response {
            if reply.reply_to.as_deref() == Some(request.id.as_str()) {
                result["reply"] = view(db, who, &reply)?;
                result["state"] = json!("replied");
            } else {
                result["incoming"] = view(db, who, &reply)?;
                result["state"] = json!("incoming");
                result["continue_command"] = json!(format!(
                    "{} reply {} --resume {} -",
                    transport::cli(&db.root, who)?,
                    reply.id,
                    request.id
                ));
            }
        } else {
            result["state"] = json!(if fail_fast { "not_awake" } else { "timeout" });
            result["recovery"] =
                json!("消息已保留。用 status 查询回执或 inbox 收取迟到回复，不要盲目重发。");
        }
    }
    Ok(result)
}

fn role_gate(db: &Store, target: &str) -> Result<Option<std::fs::File>> {
    if !target.contains(':') && Host::parse(target).is_err() && crate::team::present(&db.conn)? {
        return Ok(Some(crate::team::gate(&db.root, false)?));
    }
    Ok(None)
}
