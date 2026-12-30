//! A single serial worker handles hourly checks and activity. All mailbox
//! work and local service probes run outside the asynchronous runtime pool.
use super::{
    Ports, State, apply, confirmation, deliver, due, escalation, live, read, reconcile, scan,
};
use crate::{global::Profile, store::now};
use anyhow::Result;
use scan::Mode;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::Notify,
    time::{Instant, sleep_until},
};

struct Schedule {
    timer: Duration,
    quiet: Duration,
}

impl Schedule {
    fn after(timer: Duration) -> Self {
        Self {
            timer,
            quiet: Duration::ZERO,
        }
    }

    fn next(s: &State, at: i64, daemon: bool) -> Self {
        let mut delay = due(s, at);
        if let Some(deadline) = escalation::deadline(s) {
            delay = delay.min(deadline.saturating_sub(at));
        }
        let mut quiet = 0;
        if daemon {
            if let Some(receipt) = &s.receipt {
                quiet = receipt
                    .at_ms
                    .saturating_add(live::QUIET_MS)
                    .saturating_sub(at)
                    .clamp(0, live::QUIET_MS);
            }
            if let Some(deadline) = confirmation(s) {
                delay = delay.min(deadline.saturating_sub(at));
            }
        }
        Self {
            timer: Duration::from_millis(delay.max(1) as u64),
            quiet: Duration::from_millis(quiet as u64),
        }
    }
}

// Some(ports) is the embedded UI fallback. None is the independent daemon.
// No timer is armed when monitoring is disabled or the UI yields ownership.
fn tick(ports: Option<Ports>, at: i64) -> Result<Option<Schedule>> {
    if ports.is_some() && crate::daemon::running() {
        return Ok(None);
    }
    let profile = Profile::discover()?;
    if profile.health_bytes()?.is_none() {
        return Ok(None);
    }
    let Ok(_guard) = profile.lock_health() else {
        return Ok(Some(Schedule::after(Duration::from_secs(2))));
    };
    let Some(mut s) = read(&profile)? else {
        return Ok(None);
    };
    let daemon = ports.is_none();
    let activity = due(&s, at) > 0;
    if !daemon && crate::daemon::running() {
        return Ok(None);
    }
    escalation::restore(&profile, &mut s)?;
    escalation::recover(&profile, &mut s, ports, at)?;
    if !daemon && activity {
        return Ok(Some(Schedule::next(&s, at, false)));
    }
    let old = s.last.as_ref();
    let mode = match (daemon, activity) {
        (false, _) => Mode::Standard,
        (true, true) => Mode::Activity(old),
        (true, false) => Mode::Hourly(old),
    };
    let (services, board) = if activity {
        (None, None)
    } else {
        (ports.or_else(crate::daemon::workbench_ports), s.board_port)
    };
    let mut snapshot = scan::collect(&profile, s.from_ms, at, services, board, mode)?;
    let updated = escalation::plan(&profile, &s, &mut snapshot, activity);
    // Ordinary traffic must not rewrite health.json or contact the recipient.
    if activity
        && !updated
        && (s.pending.is_none() || s.blocked)
        && let (Some(before), Some(after)) = (
            s.last.as_ref().and_then(|v| v.live.as_ref()),
            &snapshot.live,
        )
        && before.issues == after.issues
        && before.waiting == after.waiting
        && before.due_ms == after.due_ms
    {
        return Ok(Some(Schedule::next(&s, now(), true)));
    }
    let prior = reconcile(&profile, &mut s);
    apply(
        &mut s,
        snapshot,
        activity,
        prior,
        |state| super::checkpoint(&profile, state),
        |target, item, at| deliver(&profile, target, item, at),
    )?;
    // apply committed the new baseline and lead ticket under health.lock.
    // A restart after this point reconciles that exact ticket first.
    escalation::flush(&profile, &mut s)?;
    Ok(Some(Schedule::next(&s, now(), daemon)))
}

#[cfg(test)]
pub(super) fn observe_daemon(at: i64) -> Result<()> {
    tick(None, at).map(drop)
}

async fn run(ports: Option<Ports>) -> Option<Schedule> {
    match tokio::task::spawn_blocking(move || tick(ports, now())).await {
        Ok(Ok(next)) => next,
        _ => {
            eprintln!("HIAI 巡检未完成，请在本机检查 health status");
            Some(Schedule::after(Duration::from_secs(3600)))
        }
    }
}

pub(crate) fn start(ports: Ports, changed: Arc<Notify>) {
    tokio::spawn(async move {
        let mut next = Some(Schedule::after(Duration::from_secs(1)));
        loop {
            if let Some(plan) = next {
                let _ = tokio::time::timeout(plan.timer, changed.notified()).await;
            } else {
                changed.notified().await;
            }
            next = run(Some(ports)).await;
        }
    });
}

pub(crate) fn start_daemon(config: Arc<Notify>, activity: Arc<Notify>) {
    tokio::spawn(async move {
        let mut next = Some(Schedule::after(Duration::from_secs(1)));
        loop {
            if let Some(plan) = next {
                let start = Instant::now();
                let mut deadline = start + plan.timer;
                // Never slide the first edge or an earlier hourly deadline
                // forward, even under a continuous stream of traffic.
                loop {
                    tokio::select! {
                        biased;
                        _ = config.notified() => break,
                        _ = sleep_until(deadline) => break,
                        _ = activity.notified() => {
                            let merged = Instant::now() + Duration::from_millis(live::MERGE_MS as u64);
                            deadline = deadline.min(merged.max(start + plan.quiet));
                        }
                    }
                }
            } else {
                config.notified().await;
            }
            next = run(None).await;
        }
    });
}
