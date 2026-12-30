//! Reconcile the original key before considering an interrupted escalation.
//! Only a blocked, pinned ticket can enter this path. An activity event is
//! never evidence that another hour passed or that a submission failed.
use super::*;
use crate::global;
use std::fs::File;

const BACKOFF: [i64; 5] = [2_000, 5_000, 15_000, 45_000, 120_000];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Block {
    MissingTarget,
    TargetInvalid,
    TicketConflict,
    OutcomeUnknown,
    EvidenceUnavailable,
    LocalBusy,
    LocalUnavailable,
}

type Attempt<T> = std::result::Result<T, Block>;

impl Block {
    pub(super) fn classify(e: &anyhow::Error) -> Self {
        match escalation_io::cause(e) {
            "local_busy" => Self::LocalBusy,
            "local_unavailable" => Self::LocalUnavailable,
            "target_invalid" => Self::TargetInvalid,
            "ticket_conflict" => Self::TicketConflict,
            _ => Self::OutcomeUnknown,
        }
    }
    fn transient(self) -> bool {
        matches!(
            self,
            Self::LocalBusy | Self::LocalUnavailable | Self::EvidenceUnavailable
        )
    }
}

impl Incident {
    pub(super) fn no_new_mail(&self) -> bool {
        self.message.is_some()
            || self.route.is_some()
            || self.lookup_only
            || matches!(
                self.blocked_reason,
                Some(Block::TicketConflict | Block::OutcomeUnknown)
            )
    }

    pub(super) fn record_receipt(&mut self, receipt: &Receipt) {
        self.message = Uuid::parse_str(&receipt.message_id).ok();
        self.route = Some(status::code(&receipt.route).to_owned());
        self.blocked_reason = None;
        self.retry_at_ms = None;
        self.state = Stage::Escalated;
        self.confirmed = false;
        self.lookup_only = false;
    }

    pub(super) fn block(&mut self, why: Block, at: i64, may_insert: bool) {
        self.confirmed = false;
        self.state = Stage::Blocked;
        self.lookup_only |= !may_insert
            || self.no_new_mail()
            || matches!(why, Block::TicketConflict | Block::OutcomeUnknown);
        self.blocked_reason = Some(why);
        self.retry_at_ms = if why.transient() && self.ticket.is_some() && self.lead.is_some() {
            BACKOFF
                .get(usize::from(self.retry_count))
                .map(|ms| at.saturating_add(*ms))
        } else {
            None
        };
    }

    fn due(&self, at: i64, hourly: bool) -> bool {
        self.state == Stage::Blocked
            && self.ticket.is_some()
            && self.lead.is_some()
            && ((hourly
                && self.retry_at_ms.is_none()
                && self.blocked_reason.is_some_and(Block::transient))
                || (self.blocked_reason.is_none()
                    && self.retry_count == 0
                    && self.retry_at_ms.is_none())
                || self
                    .retry_at_ms
                    .is_some_and(|t| t <= at && usize::from(self.retry_count) < BACKOFF.len()))
    }

    fn verify(&mut self, scan: &Snapshot) -> Attempt<()> {
        let at = scan.checked_ms;
        if let Some(project) = self.project.as_ref() {
            if scan.registry_failed
                || !scan.verified_sources.contains(project)
                || (self.code == Code::Blocker && scan.unverified_blockers.contains(project))
            {
                return Err(Block::EvidenceUnavailable);
            }
        }
        let Some(issue) = scan
            .issues
            .iter()
            .find(|i| i.project == self.project && i.code == self.code && i.count > 0)
        else {
            self.close(at);
            return Ok(());
        };
        let mut rows = self
            .project
            .as_ref()
            .and_then(|p| scan.evidence.get(&(p.clone(), self.code)))
            .cloned()
            .unwrap_or_default();
        rows.sort_unstable();
        let keyed = matches!(
            self.code,
            Code::Delivery | Code::Backlog | Code::Blocker | Code::Stuck
        );
        if keyed && (self.rows.is_empty() || rows.is_empty()) {
            return Err(Block::EvidenceUnavailable);
        }
        if !overlaps(&self.rows, &rows) {
            self.close(at);
            return Ok(());
        }
        let persistent = self.rounds >= 2
            && (!keyed
                || self.hourly.iter().any(|id| {
                    self.rows.iter().any(|r| r.0 == *id)
                        && rows.binary_search_by_key(id, |r| r.0).is_ok()
                }));
        let eligible = match self.reason {
            Some(Reason::Persistent) => persistent,
            Some(Reason::Worsened) => persistent || (self.count > 1 && issue.count >= self.count),
            Some(Reason::NewFailure) => {
                self.code == Code::Delivery
                    && self.rows.iter().any(|old| {
                        old.1 > 0
                            && rows
                                .binary_search_by_key(&old.0, |r| r.0)
                                .is_ok_and(|n| rows[n].1 > 0)
                    })
            }
            Some(Reason::Critical) => matches!(self.code, Code::Blocker | Code::Stuck),
            None => false,
        };
        if !eligible {
            return Err(Block::EvidenceUnavailable);
        }
        if self.reason == Some(Reason::Worsened) && issue.count < self.count {
            self.reason = Some(Reason::Persistent);
        }
        self.count = issue.count;
        if rows.len() > 512 {
            rows.drain(256..rows.len() - 256);
        }
        self.rows = rows;
        Ok(())
    }
}

pub(in crate::health) fn deadline(s: &State) -> Option<i64> {
    s.last
        .as_ref()?
        .escalation
        .as_ref()?
        .incidents
        .iter()
        .filter(|i| {
            i.state == Stage::Blocked
                && i.ticket.is_some()
                && i.lead.is_some()
                && usize::from(i.retry_count) < BACKOFF.len()
        })
        .filter_map(|i| i.retry_at_ms)
        .min()
}

// Only the enrollment that originally owned the issue may supply evidence.
// Locks are non-blocking, and no lock failure grants a different recipient.
fn lock(profile: &Profile, lib: &Library, id: &str) -> Attempt<File> {
    let root = lib.resolve(id).map_err(|_| {
        if Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id)
            && profile
                .grants()
                .join(format!("{id}.json"))
                .try_exists()
                .ok()
                == Some(false)
        {
            Block::TargetInvalid
        } else {
            Block::LocalUnavailable
        }
    })?;
    let guard = global::enrollment_lock(&root).map_err(|e| {
        if matches!(
            e.downcast_ref::<std::fs::TryLockError>(),
            Some(std::fs::TryLockError::WouldBlock)
        ) {
            Block::LocalBusy
        } else {
            Block::LocalUnavailable
        }
    })?;
    if lib.resolve(id).map_err(|_| Block::LocalUnavailable)? != root {
        return Err(Block::TargetInvalid);
    }
    Ok(guard)
}

fn replace(state: &mut State, events: &[Incident]) {
    if let Some(book) = state.last.as_mut().and_then(|s| s.escalation.as_mut()) {
        for item in &mut book.incidents {
            if let Some(new) = events.iter().find(|i| i.id == item.id) {
                *item = new.clone();
            }
        }
    }
}

struct Check<'a> {
    profile: &'a Profile,
    ticket: Uuid,
    at: i64,
    ports: Option<Ports>,
}

impl Check<'_> {
    fn attempt(&self, s: &mut State, events: &mut [Incident]) -> Attempt<Option<Receipt>> {
        let profile = self.profile;
        let ticket = self.ticket;
        let last = s.last.as_ref().ok_or(Block::EvidenceUnavailable)?;
        let book = last.escalation.as_ref().ok_or(Block::EvidenceUnavailable)?;
        let related = || book.incidents.iter().filter(|e| e.ticket == Some(ticket));
        let lib = Library::new(None).map_err(|_| Block::LocalUnavailable)?;
        let enrollment = lock(profile, &lib, &s.target.project)?;
        let lead = escalation_io::recipient(profile, &s.target).map_err(|e| Block::classify(&e))?;
        let pin = LeadPin::of(&lead);
        if related().any(|i| i.lead != Some(pin)) {
            return Err(Block::TargetInvalid);
        }
        let id = ticket.to_string();
        if let Some(r) = escalation_io::lookup(profile, &s.target, &lead, &id)
            .map_err(|e| Block::classify(&e))?
        {
            if related().any(|i| i.message.is_some_and(|m| m.to_string() != r.message_id)) {
                return Err(Block::TicketConflict);
            }
            return Ok(Some(r));
        }
        if ticket.is_nil()
            || related()
                .any(|i| i.no_new_mail() || !matches!(i.state, Stage::Closed | Stage::Blocked))
        {
            return Err(Block::OutcomeUnknown);
        }
        let sources = events
            .iter()
            .filter_map(|i| i.project.clone())
            .collect::<BTreeSet<_>>();
        let mut locks = vec![enrollment];
        for project in &sources {
            if project != &s.target.project {
                locks.push(lock(profile, &lib, project)?);
            }
        }
        let ports = events
            .iter()
            .any(|i| matches!(i.code, Code::Workbench | Code::Board))
            .then(|| self.ports.or_else(crate::daemon::workbench_ports))
            .flatten();
        let wallpaper = events
            .iter()
            .any(|i| i.code == Code::Wallpaper)
            .then_some(s.board_port)
            .flatten();
        let scan = scan::collect(
            profile,
            s.from_ms,
            self.at,
            ports,
            wallpaper,
            Mode::Verify(last, &sources),
        )
        .map_err(|_| Block::EvidenceUnavailable)?;
        let mut checked = events.to_vec();
        for i in &mut checked {
            i.verify(&scan)?;
        }
        events.clone_from_slice(&checked);
        let active = events
            .iter()
            .filter(|i| i.state != Stage::Closed)
            .collect::<Vec<_>>();
        if active.is_empty() {
            return Ok(None);
        }
        let body = text(&active);
        // A crash after this checkpoint can only reconcile this ticket.
        // Explicit evidence of a pre-commit failure re-arms bounded checks.
        for i in &mut checked {
            if i.state != Stage::Closed {
                i.state = Stage::Pending;
                i.lookup_only = true;
                i.retry_at_ms = None;
            }
        }
        replace(s, &checked);
        checkpoint(profile, s).map_err(|_| Block::LocalUnavailable)?;
        escalation_io::send_locked(profile, &s.target, &lead, &id, &body, self.at, locks)
            .map(Some)
            .map_err(|e| Block::classify(&e))
    }
}

pub(in crate::health) fn recover(
    profile: &Profile,
    s: &mut State,
    ports: Option<Ports>,
    at: i64,
) -> Result<()> {
    let Some(book) = s.last.as_ref().and_then(|last| last.escalation.as_ref()) else {
        return Ok(());
    };
    // An exhausted backoff does not spin. The next real hourly boundary
    // may recheck the same transient issue without resetting its budget.
    let hourly = due(s, at) == 0
        && book
            .last_hour_ms
            .is_some_and(|t| at.saturating_sub(t) >= HOUR);
    let tickets = book
        .incidents
        .iter()
        .filter(|i| i.due(at, hourly))
        .filter_map(|i| i.ticket)
        .collect::<BTreeSet<_>>();
    for ticket in tickets {
        let mut events = s
            .last
            .as_ref()
            .and_then(|last| last.escalation.as_ref())
            .into_iter()
            .flat_map(|b| &b.incidents)
            .filter(|i| i.ticket == Some(ticket) && i.state == Stage::Blocked)
            .cloned()
            .collect::<Vec<_>>();
        if events.is_empty() {
            continue;
        }
        for i in &mut events {
            if i.retry_at_ms.is_some() {
                i.retry_count = i.retry_count.saturating_add(1);
            }
        }
        let result = Check {
            profile,
            ticket,
            at,
            ports,
        }
        .attempt(s, &mut events);
        for i in &mut events {
            if i.state == Stage::Closed {
                continue;
            }
            match &result {
                Ok(Some(r)) => i.record_receipt(r),
                Ok(None) => {}
                Err(reason) => i.block(*reason, at, true),
            }
        }
        replace(s, &events);
        checkpoint(profile, s)?;
    }
    Ok(())
}
