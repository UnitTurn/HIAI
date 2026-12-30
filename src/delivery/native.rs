//! All four sources enter here after their business transaction committed.
//! A sender may retry only when the transport proves no host write occurred.
use super::status;
use crate::{
    direct, events,
    identity::Peer,
    recovery,
    store::{Message, Route, Store},
    transport::{self, NativeOutcome},
};
use anyhow::{Context, Result};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Mailbox,
    Notice,
}

impl Origin {
    pub(crate) fn is_notice(self) -> bool {
        self == Self::Notice
    }
}

type Receipt = (&'static str, Option<String>);

/// Both foreground dispatch and durable recovery resolve a host result with
/// this policy. The two sinks own different compare-and-set predicates:
/// the original reservation versus a specific claimed retry attempt.
pub(crate) fn settle(
    outcome: &NativeOutcome,
    not_sent: impl FnOnce() -> Result<bool>,
    commit: impl FnOnce(&'static str) -> Result<()>,
) -> Result<Receipt> {
    let route = match outcome {
        NativeOutcome::NotSent(_) => {
            if not_sent()? {
                "retry_pending"
            } else {
                "push_failed"
            }
        }
        NativeOutcome::Accepted(s) if status::get(s).native_final && !status::is_failure(s) => {
            commit(s)?;
            *s
        }
        NativeOutcome::Accepted(_) | NativeOutcome::Unknown(_) => {
            // Never trust an unrecognized acknowledgement, and never let it
            // enter the proven-not-sent branch.
            commit("delivery_unknown")?;
            "delivery_unknown"
        }
    };
    let state = status::get(route);
    let warning = (state.failure || route == "retry_pending").then(|| state.detail.clone());
    Ok((route, warning))
}

fn finish(
    db: &Store,
    id: &str,
    outcome: &NativeOutcome,
    enqueue: impl FnOnce(&Store) -> Result<bool>,
) -> Result<Receipt> {
    settle(
        outcome,
        || {
            if matches!(enqueue(db), Ok(true)) {
                return Ok(true);
            }
            // No retry row owns this definite failure. A later legal hook can
            // claim it, but the original caller cannot repeat the submission.
            db.finish_push(id, "push_failed")?;
            Ok(false)
        },
        |route| db.finish_push(id, route),
    )
}

fn send_batch(db: &Store, message: &Message, to: Peer, origin: Origin) -> Result<Receipt> {
    let ids = direct::native_batch(db, to, &message.id)?;
    if ids.is_empty() {
        return Ok((direct::owned_route(db, to, &message.id)?, None));
    }
    let outcome = transport::submit(db, &ids, to, origin);
    let mut primary = None;
    let mut incomplete = false;
    for id in &ids {
        let result = finish(db, id, &outcome, |db| {
            recovery::enqueue_reserved(db, id, to)
        });
        if id == &message.id {
            primary = Some(result)
        } else if result.is_err() {
            incomplete = true;
        }
    }
    let (route, mut warning) = primary.context("原生批次缺少当前消息")??;
    if incomplete && warning.is_none() {
        warning = Some("部分同批回执未确认，请按原消息编号查询，不要重新发送".into());
    }
    Ok((route, warning))
}

pub(crate) fn native(
    db: &mut Store,
    message: &Message,
    no_push: bool,
    origin: Origin,
) -> Result<Receipt> {
    if message.silent {
        return Ok(("silent", None));
    }
    let to = message.to.parse()?;
    let mut plan = db.plan(message, to, no_push)?;
    if let Route::Active(turn) = plan {
        match transport::steer(db, &message.id, to, &turn, origin)? {
            Some(NativeOutcome::Accepted(route)) if status::get(route).phase == "host" => {
                return Ok((route, None));
            }
            Some(NativeOutcome::Unknown(_) | NativeOutcome::Accepted(_)) => {
                return Ok((
                    "delivery_unknown",
                    Some(status::get("delivery_unknown").detail.clone()),
                ));
            }
            None | Some(NativeOutcome::NotSent(_)) => {
                // A hook can win a reservation while the host checks the
                // live turn. Re-plan at most once; never steer twice.
                plan = db.plan(message, to, no_push)?;
            }
        }
    }
    match plan {
        Route::Active(_) => Ok(("hook_pending", None)),
        Route::Wake => transport::wake(db, message, to),
        Route::Local(route) => {
            if matches!(route, "hook_signal" | "peer_signal" | "reply_signal") {
                events::wake(&db.root, to)?;
            }
            Ok((route, None))
        }
        Route::Native => send_batch(db, message, to, origin),
    }
}
