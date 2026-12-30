//! The existing health lock serializes both the hourly observation and
//! notification intent. A stable ticket is saved before any external send.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
mod resume;
#[cfg(test)]
mod resume_tests;
use resume::Block;
pub(super) use resume::{deadline, recover};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Watching,
    Pending,
    Blocked,
    Escalated,
    Closed,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Persistent,
    Worsened,
    NewFailure,
    Critical,
}

type Rows = Vec<(i64, u8)>;

// A commitment can compare a freshly verified seat, but cannot address a
// message. No session address or binding token belongs in a health snapshot.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(from = "StoredPin")]
struct LeadPin([u8; 32]);

impl LeadPin {
    fn of(lead: &Target) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"hiai-health-lead-v1");
        for value in [&lead.project, &lead.role, &lead.address, &lead.binding] {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
        Self(hash.finalize().into())
    }
}

// Earlier pre-release snapshots stored a complete target. Accept that
// representation on input only. Never serialize it again.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredPin {
    Digest([u8; 32]),
    Legacy(Target),
}

impl From<StoredPin> for LeadPin {
    fn from(value: StoredPin) -> Self {
        match value {
            StoredPin::Digest(digest) => Self(digest),
            StoredPin::Legacy(target) => Self::of(&target),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Incident {
    id: Uuid,
    lead: Option<LeadPin>,
    project: Option<String>,
    code: Code,
    count: u64,
    // Private evidence, never in a workbench view or alert.
    rows: Rows,
    hourly: Vec<i64>,
    rounds: u32,
    first_ms: i64,
    last_ms: i64,
    closed_ms: Option<i64>,
    state: Stage,
    reason: Option<Reason>,
    ticket: Option<Uuid>,
    route: Option<String>,
    message: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_reason: Option<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_at_ms: Option<i64>,
    #[serde(default)]
    retry_count: u8,
    #[serde(default)]
    lookup_only: bool,
    // A saved intent permits reconciliation only. Only this observation
    // can authorize a new mailbox insertion for the same evidence.
    #[serde(skip)]
    confirmed: bool,
    // Only computed on a read-only status query, never a recovery input.
    #[serde(skip)]
    receipt_state: escalation_io::ReceiptState,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Book {
    last_hour_ms: Option<i64>,
    incidents: Vec<Incident>,
}

fn overlaps(old: &Rows, rows: &Rows) -> bool {
    if old.is_empty() || rows.is_empty() {
        return old.is_empty() && rows.is_empty();
    }
    old.iter()
        .any(|(seq, _)| rows.binary_search_by_key(seq, |v| v.0).is_ok())
}

impl Incident {
    fn new(issue: &Issue, at: i64, lead: Option<LeadPin>) -> Self {
        Self {
            id: Uuid::new_v4(),
            lead,
            project: issue.project.clone(),
            code: issue.code,
            count: issue.count,
            rows: vec![],
            hourly: vec![],
            rounds: 0,
            first_ms: at,
            last_ms: at,
            closed_ms: None,
            state: Stage::Watching,
            reason: None,
            ticket: None,
            route: None,
            message: None,
            blocked_reason: None,
            retry_at_ms: None,
            retry_count: 0,
            lookup_only: false,
            confirmed: false,
            receipt_state: Default::default(),
        }
    }

    fn close(&mut self, at: i64) {
        self.state = Stage::Closed;
        self.closed_ms = Some(at);
        self.rows.clear();
        self.hourly.clear();
        self.retry_at_ms = None;
        // A closed event may still have a receipt to reconcile. allows()
        // never grants a recovery or a late delivery for a closed event.
        self.confirmed = false;
    }

    // A legacy intent without an original recipient cannot be delivered or
    // inherited by a later seat. Normalize before lookup as well as on scan.
    // Keep any evidence of a previous mailbox write intact.
    fn block_unpinned(&mut self) -> bool {
        if self.lead.is_some() || !matches!(self.state, Stage::Pending | Stage::Blocked) {
            return false;
        }
        let was_pending = self.state == Stage::Pending;
        self.state = Stage::Blocked;
        self.confirmed = false;
        let missing = self.blocked_reason.is_none();
        self.blocked_reason.get_or_insert(Block::MissingTarget);
        self.retry_at_ms = None;
        let orphan = self.message.is_none() && self.route.is_none() && self.ticket.take().is_some();
        was_pending || orphan || missing
    }

    fn observe(
        &mut self,
        issue: &Issue,
        rows: Rows,
        at: i64,
        hour: bool,
        batch: Uuid,
        legacy: bool,
    ) {
        let increased = issue.count > self.count;
        let critical = matches!(issue.code, Code::Blocker | Code::Stuck)
            && (self.reason.is_none()
                || increased
                || rows
                    .iter()
                    .any(|(id, _)| self.rows.binary_search_by_key(id, |v| v.0).is_err()));
        let new_failure = rows.iter().any(|(id, kind)| {
            *kind > 0
                && self
                    .rows
                    .binary_search_by_key(id, |v| v.0)
                    .map_or(true, |i| self.rows[i].1 == 0)
        });
        let changed = self.rows != rows || self.count != issue.count;
        if changed || hour {
            self.last_ms = at;
        }
        // Only evidence surviving the previous hourly sample can advance a
        // streak. An intervening recovery cannot be undone by a later event.
        self.hourly
            .retain(|id| rows.binary_search_by_key(id, |v| v.0).is_ok());
        if !rows.is_empty() && self.hourly.is_empty() {
            self.rounds = 0;
        }
        if hour {
            self.rounds = self.rounds.saturating_add(1);
            self.hourly = rows.iter().map(|r| r.0).collect();
        }
        self.count = issue.count;
        self.rows = rows;
        let reason = if critical {
            Some(Reason::Critical)
        } else if new_failure && !legacy {
            Some(Reason::NewFailure)
        } else if increased {
            Some(Reason::Worsened)
        } else if self.rounds >= 2 && self.reason.is_none() {
            Some(Reason::Persistent)
        } else {
            None
        };
        let was_pending = self.state == Stage::Pending;
        if let Some(reason) = reason
            && self.state != Stage::Blocked
        {
            self.reason = Some(reason);
            if self.lead.is_some() && !matches!(self.state, Stage::Pending | Stage::Blocked) {
                self.ticket = Some(batch);
                self.route = None;
                self.message = None;
                self.retry_at_ms = None;
                self.retry_count = 0;
                self.lookup_only = false;
                self.blocked_reason = None;
            }
            self.state = Stage::Pending;
            self.block_unpinned();
        }
        self.confirmed = self.state == Stage::Pending && (!was_pending || hour);
    }
}

impl Book {
    pub(super) fn projects(&self) -> impl Iterator<Item = &str> {
        self.incidents
            .iter()
            .filter(|i| i.state != Stage::Closed)
            .filter_map(|i| i.project.as_deref())
    }

    pub(super) fn deliveries(&self, project: &str) -> Vec<i64> {
        self.incidents
            .iter()
            .find(|i| {
                i.code == Code::Delivery
                    && i.state != Stage::Closed
                    && i.project.as_deref() == Some(project)
            })
            .map(|i| i.rows.iter().map(|v| v.0).collect())
            .unwrap_or_default()
    }

    pub(super) fn allows(&self, batch: &str, lead: &Target) -> bool {
        let Ok(id) = Uuid::parse_str(batch) else {
            return false;
        };
        let pin = LeadPin::of(lead);
        self.incidents.iter().any(|i| {
            i.ticket == Some(id)
                && i.lead == Some(pin)
                && matches!(i.state, Stage::Pending | Stage::Escalated)
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.incidents.iter().any(|i| i.state == Stage::Pending)
    }

    fn advance(
        &mut self,
        scan: &Snapshot,
        activity: bool,
        previous: &[Issue],
        resolve: impl FnOnce() -> Option<Target>,
    ) {
        let at = scan.checked_ms;
        let hour = !activity
            && self
                .last_hour_ms
                .is_none_or(|last| at.saturating_sub(last) >= HOUR);
        let mut batches = BTreeMap::new();
        let mut resolve = Some(resolve);
        let mut pin = None;
        let mut next = Vec::new();
        let mut active = BTreeMap::new();
        let unseen = |project: Option<&String>, code| {
            project.is_some_and(|p| {
                scan.registry_failed
                    || (scan.unobserved.contains(p)
                        && (code != Code::Project
                            || scan.registered.as_ref().is_some_and(|g| !g.contains(p))))
                    || (code == Code::Blocker && scan.unverified_blockers.contains(p))
            })
        };
        for mut item in self.incidents.drain(..) {
            item.confirmed = false;
            item.block_unpinned();
            if item.state == Stage::Closed {
                next.push(item);
                continue;
            }
            // Withdrawal makes the source unverifiable, never resolved.
            // Preserve the incident and any receipt, but end all timers.
            if item
                .project
                .as_ref()
                .is_some_and(|id| scan.revoked.contains(id))
            {
                item.block(Block::TargetInvalid, at, false);
                next.push(item);
                continue;
            }
            let unobserved = unseen(item.project.as_ref(), item.code);
            if unobserved || (activity && !matches!(item.code, Code::Delivery | Code::Blocker)) {
                if hour && unobserved && !(item.state == Stage::Blocked && item.ticket.is_some()) {
                    item.rounds = 0;
                    item.hourly.clear();
                }
                next.push(item);
            } else {
                active.insert((item.project.clone(), item.code), item);
            }
        }
        let mut seen = BTreeSet::new();
        for issue in &scan.issues {
            let key = (issue.project.clone(), issue.code);
            if !seen.insert(key.clone()) || issue.count == 0 {
                continue;
            }
            if activity && !matches!(issue.code, Code::Delivery | Code::Blocker) {
                continue;
            }
            if unseen(issue.project.as_ref(), issue.code) {
                continue;
            }
            let mut rows = issue
                .project
                .as_ref()
                .and_then(|p| scan.evidence.get(&(p.clone(), issue.code)))
                .cloned()
                .unwrap_or_default();
            rows.sort_unstable();
            rows.dedup_by_key(|v| v.0);
            // Keep old and recent witnesses under the bounded health file.
            if rows.len() > 512 {
                rows.drain(256..rows.len() - 256);
            }
            let prior = active.remove(&key);
            let legacy = prior.is_none()
                && self.last_hour_ms.is_none()
                && previous.iter().any(|old| {
                    old.project == issue.project
                        && old.code == issue.code
                        && old.count >= issue.count
                        && old.latest_seq == issue.latest_seq
                });
            let mut item = if let Some(old) = prior.as_ref().filter(|e| overlaps(&e.rows, &rows)) {
                old.clone()
            } else {
                if let Some(mut old) = prior {
                    old.close(at);
                    next.push(old);
                }
                // Capture absence as well as a valid seat once per event.
                // A target added later can only receive a new incident.
                if let Some(resolve) = resolve.take() {
                    pin = resolve().as_ref().map(LeadPin::of);
                }
                Incident::new(issue, at, pin)
            };
            let batch = *batches.entry(item.lead).or_insert_with(Uuid::new_v4);
            item.observe(issue, rows, at, hour, batch, legacy);
            next.push(item);
        }
        for (_, mut done) in active {
            done.close(at);
            next.push(done);
        }
        if hour {
            self.last_hour_ms = Some(at)
        }
        next.sort_by_key(|i| {
            (
                i.state == Stage::Closed,
                std::cmp::Reverse(i.closed_ms),
                i.first_ms,
                i.id,
            )
        });
        let open = next.iter().take_while(|i| i.state != Stage::Closed).count();
        next.truncate(open + 32);
        self.incidents = next;
    }
}

pub(super) fn plan(
    profile: &Profile,
    state: &State,
    report: &mut Snapshot,
    activity: bool,
) -> bool {
    let last = state.last.as_ref();
    let previous = last.map(Snapshot::baseline).unwrap_or_default();
    let before = last.and_then(|s| s.escalation.as_ref());
    report.retain_unobserved(profile, &previous, before);
    let mut book = before.cloned().unwrap_or_default();
    let mut unavailable = None;
    book.advance(
        report,
        activity,
        &previous,
        || match escalation_io::recipient(profile, &state.target) {
            Ok(lead) => Some(lead),
            Err(error) => {
                let reason = Block::classify(&error);
                if matches!(reason, Block::LocalBusy | Block::LocalUnavailable) {
                    unavailable = Some(reason);
                }
                None
            }
        },
    );
    if let Some(reason) = unavailable {
        for event in book.incidents.iter_mut().filter(|i| {
            i.lead.is_none() && i.first_ms == report.checked_ms && i.state != Stage::Closed
        }) {
            event.blocked_reason = Some(reason);
        }
    }
    let changed = before != Some(&book);
    report.escalation = Some(book);
    changed
}

fn text(events: &[&Incident]) -> String {
    let mut body = String::from(
        "[HIAI Rust 巡检升级] 请核对持续或加重的异常。仅含脱敏计数。投递不明请按原记录核对，勿重投、代签或修改服务。\n",
    );
    for event in events.iter().take(20) {
        let why = match event.reason {
            Some(Reason::Persistent) => "持续未解决",
            Some(Reason::NewFailure) if event.rows.iter().any(|r| r.1 == 2) => "结果不明待核对",
            Some(Reason::NewFailure) => "新确认失败",
            Some(Reason::Critical) => "关键阻断",
            _ => "异常加重",
        };
        body.push_str(&format!(
            "事件 {} · {} × {} · 小时巡检 {} 轮 · {why}\n",
            &event.id.simple().to_string()[..12],
            event.code.label(),
            event.count,
            event.rounds
        ));
    }
    if events.len() > 20 {
        body.push_str(&format!(
            "另有 {} 项，请查看 health status。",
            events.len() - 20
        ));
    }
    body
}

/// While holding health.lock, reconcile existing mail even on a quiet
/// restart. No observation or new submission is allowed in this phase.
pub(super) fn restore(profile: &Profile, state: &mut State) -> Result<()> {
    settle(profile, state, false)
}

pub(super) fn flush(profile: &Profile, state: &mut State) -> Result<()> {
    settle(profile, state, true)
}

fn settle(profile: &Profile, state: &mut State, after_scan: bool) -> Result<()> {
    let Some(book) = state.last.as_mut().and_then(|s| s.escalation.as_mut()) else {
        return Ok(());
    };
    let mut changed = false;
    for item in &mut book.incidents {
        changed |= item.block_unpinned();
    }
    if !book.pending() {
        if changed {
            checkpoint(profile, state)?;
        }
        return Ok(());
    }
    let tickets = book
        .incidents
        .iter()
        .filter(|i| i.state == Stage::Pending)
        .filter_map(|i| i.ticket)
        .collect::<BTreeSet<_>>();
    let current = escalation_io::recipient(profile, &state.target);
    for ticket in tickets {
        let selected = |i: &Incident| i.ticket == Some(ticket) && i.state == Stage::Pending;
        let id = ticket.to_string();
        let send = || -> Result<Option<Receipt>, Block> {
            let events = book
                .incidents
                .iter()
                .filter(|i| selected(i))
                .collect::<Vec<_>>();
            let lead = current.as_ref().map_err(Block::classify)?;
            let pin = LeadPin::of(lead);
            if !events.iter().all(|i| i.lead == Some(pin)) {
                return Err(Block::TargetInvalid);
            }
            if let Some(receipt) = escalation_io::lookup(profile, &state.target, lead, &id)
                .map_err(|e| Block::classify(&e))?
            {
                if events.iter().any(|i| {
                    i.message
                        .is_some_and(|m| m.to_string() != receipt.message_id)
                }) {
                    return Err(Block::TicketConflict);
                }
                return Ok(Some(receipt));
            }
            if book
                .incidents
                .iter()
                .any(|i| i.ticket == Some(ticket) && i.no_new_mail())
            {
                return Err(Block::OutcomeUnknown);
            }
            if !after_scan || !events.iter().all(|i| i.confirmed) {
                return Ok(None);
            }
            escalation_io::send(profile, &state.target, lead, &id, &text(&events), now())
                .map(Some)
                .map_err(|e| Block::classify(&e))
        };
        let result = send();
        if matches!(result, Ok(None)) {
            continue;
        }
        changed = true;
        for i in book.incidents.iter_mut().filter(|i| selected(i)) {
            i.confirmed = false;
            if let Ok(Some(r)) = &result {
                i.record_receipt(r);
            } else if let Err(reason) = result {
                // A pure pending intent was never authorised for replay.
                i.block(reason, now(), after_scan);
            }
        }
    }
    if changed {
        checkpoint(profile, state)?;
    }
    Ok(())
}

pub(super) fn refresh(profile: &Profile, state: &mut State) {
    let Some(book) = state.last.as_mut().and_then(|s| s.escalation.as_mut()) else {
        return;
    };
    for i in &mut book.incidents {
        i.receipt_state = Default::default();
    }
    if !book.incidents.iter().any(|i| i.ticket.is_some()) {
        return;
    }
    let Ok(lead) = escalation_io::recipient(profile, &state.target) else {
        return;
    };
    let pin = LeadPin::of(&lead);
    let tickets = book
        .incidents
        .iter()
        .filter(|i| i.lead == Some(pin) && !i.id.is_nil())
        .filter_map(|i| i.ticket)
        .collect::<BTreeSet<_>>();
    if tickets.is_empty() {
        return;
    }
    let Ok(cache) = escalation_io::projected_receipts(profile, &state.target, &lead, tickets)
    else {
        return;
    };
    for i in &mut book.incidents {
        let Some(ticket) = i.ticket.filter(|_| i.lead == Some(pin) && !i.id.is_nil()) else {
            continue;
        };
        if let Some((r, read)) = cache.get(&ticket)
            && let Ok(id) = Uuid::parse_str(&r.message_id)
            && i.message.is_none_or(|m| m == id)
        {
            // A closed sibling may share an old ticket but have been
            // resolved before the alert was issued for the remaining item.
            if i.message == Some(id) {
                i.receipt_state = *read;
            }
            i.route = Some(status::code(&r.route).into());
            i.message = Some(id);
            if i.state != Stage::Closed && i.blocked_reason != Some(Block::TargetInvalid) {
                i.state = Stage::Escalated;
                i.blocked_reason = None;
                i.retry_at_ms = None;
            }
        }
    }
}

pub(super) fn view(book: Option<&Book>, local: bool) -> Value {
    let records = book.map_or(&[][..], |b| b.incidents.as_slice());
    let open = records.iter().filter(|i| i.state != Stage::Closed);
    let items = records
        .iter()
        .take(96)
        .map(|i| {
            let mut value = json!({
                "id":i.id,"code":i.code,"count":i.count,"rounds":i.rounds,"state":i.state,
                "reason":i.reason,"route":i.route.as_deref().map(status::code),
                "delivery_state":i.route.as_deref().map(|s|status::get(s).phase.as_str()),
                "receipt_state":i.receipt_state,
                "target_pinned":i.lead.is_some(),
                "blocked_reason":i.blocked_reason,
                "retry_at_ms":i.retry_at_ms,"retry_count":i.retry_count,
                "first_ms":i.first_ms,"last_ms":i.last_ms,"closed_ms":i.closed_ms
            });
            if local {
                value["message_id"] = json!(i.message);
            }
            value
        })
        .collect::<Vec<_>>();
    json!({"active":open.clone().count(),"closed":records.iter().filter(|i|i.state==Stage::Closed).count(),
        "escalated":open.clone().filter(|i|i.state==Stage::Escalated).count(),
        "blocked":open.clone().filter(|i|i.state==Stage::Blocked).count(),
        "max_rounds":open.map(|i|i.rounds).max().unwrap_or(0),"last_hour_ms":book.and_then(|b|b.last_hour_ms),
        "incidents":items,"omitted":records.len().saturating_sub(96)})
}
