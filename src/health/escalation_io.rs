//! A health escalation is an operator alert addressed to one pinned desktop.
//! The caller durably records both targets and its event UUID before calling.
use super::*;

mod failure;
use failure::Reason;
pub(super) use failure::cause;

#[cfg(test)]
pub(super) mod fixture;
#[cfg(test)]
mod tests;

const PREFIX: &str = "hiai-health-lead-";
const BLOCKED: &str = "无法核实运维项目或升级目标";
const INVALID: &str = "无法核实原升级票据";

fn valid_id(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| !id.is_nil() && id.to_string() == s)
}

fn key(id: &str) -> Result<String> {
    if !valid_id(id) {
        return Err(Reason::Conflict.wrap(anyhow::anyhow!(INVALID)));
    }
    Ok(format!("{PREFIX}{id}"))
}

// Library::resolve deliberately hides the difference between an absent
// grant and one that cannot be decoded. Only a verified absence indicates
// revocation. Do not use an unreadable grant to choose a different target.
fn target_error(profile: &Profile, ops: &Target, e: anyhow::Error) -> anyhow::Error {
    if let Ok(id) = Uuid::parse_str(&ops.project)
        && !id.is_nil()
        && id.to_string() == ops.project
        && profile.grant(id).is_none()
        && profile
            .grants()
            .join(format!("{id}.json"))
            .try_exists()
            .ok()
            != Some(false)
    {
        return Reason::Unavailable.wrap(e);
    }
    Reason::Invalid.wrap(e)
}

fn registered(profile: &Profile, root: &Path, ops: &Target) -> Result<()> {
    if profile.registered_id(root).as_ref() != Some(&ops.project) {
        return Err(target_error(profile, ops, anyhow::anyhow!(BLOCKED)));
    }
    Ok(())
}

fn checked(profile: &Profile, ops: &Target) -> Result<(Store, Target)> {
    let db = target_store(profile, ops).map_err(|e| target_error(profile, ops, e))?;
    let lead = resolve_target(profile, &db.root, "@lead")?;
    ensure!(
        lead.role == "lead"
            && lead.project == ops.project
            && lead.address != ops.address
            && lead.binding != ops.binding
            && valid_id(&lead.binding)
            && valid_id(&ops.binding),
        BLOCKED
    );
    let peer: Peer = lead.address.parse()?;
    let (team_spec, _) = team::require_active(&db)?;
    ensure!(
        team_spec
            .members
            .iter()
            .filter(|m| m.role == "lead")
            .count()
            == 1
            && !team::managed(&db, peer)?
            && !peer.id.is_nil()
            && peer.to_string() == lead.address,
        BLOCKED
    );
    let exact: bool = db.conn.query_row(
        "SELECT count(*)=1 AND coalesce(min(n.role='lead' AND n.address=?1 AND n.token=?2
             AND n.bound_ms>0 AND n.bound_ms<=?3 AND p.host=?4 AND p.source='hook'),0)
         FROM hiai_native_roles n LEFT JOIN peers p ON p.address=n.address
         WHERE n.role='lead' OR n.address=?1",
        params![lead.address, lead.binding, now(), peer.host.as_str()],
        |row| row.get(0),
    )?;
    ensure!(exact, BLOCKED);
    Ok((db, lead))
}

pub(super) fn recipient(profile: &Profile, ops: &Target) -> Result<Target> {
    checked(profile, ops)
        .map(|(_, lead)| lead)
        .map_err(|e| Reason::Invalid.wrap(e))
}

fn fixed(profile: &Profile, ops: &Target, lead: &Target) -> Result<Store> {
    let (db, current) = checked(profile, ops).map_err(|e| Reason::Invalid.wrap(e))?;
    if current != *lead {
        return Err(Reason::Invalid.wrap(anyhow::anyhow!(BLOCKED)));
    }
    Ok(db)
}

// An existing key with an inconsistent target is an error, never absence.
// Do not load the body or infer acceptance from a read or a later reply.
fn existing(db: &Store, lead: &Target, key: &str) -> Result<Option<Receipt>> {
    inspect_ticket(db, lead, key).map_err(|e| Reason::Conflict.wrap(e))
}

fn inspect_ticket(db: &Store, lead: &Target, key: &str) -> Result<Option<Receipt>> {
    let _snapshot = db
        .conn
        .is_autocommit()
        .then(|| db.conn.unchecked_transaction())
        .transpose()?;
    let tx = &db.conn;
    let op = team::operator_id(db)?.context(INVALID)?;
    ensure!(op.host == Host::Operator && !op.id.is_nil(), INVALID);
    let Some((id, at, raw)) = tx
        .query_row(
            "SELECT id,created,route FROM messages WHERE sender=? AND request_key=?",
            params![op.to_string(), key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        // A replaced operator namespace must not make an existing ticket
        // look unused. Keep the normal lookup on (sender, request_key).
        let foreign: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE request_key=? AND sender IN (
               SELECT address FROM peers WHERE host='operator' AND address<>?))",
            params![key, op.to_string()],
            |r| r.get(0),
        )?;
        ensure!(!foreign, INVALID);
        return Ok(None);
    };
    ensure!(valid_id(&id) && at > 0, INVALID);
    let owned: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages m
         JOIN hiai_message_kinds k ON k.message_id=m.id AND k.kind='alert' AND k.silent=0
         JOIN hiai_direct_targets d ON d.message_id=m.id AND d.recipient=k.recipient_role
         JOIN hiai_native_roles n ON n.role=d.recipient AND n.address=m.dest AND n.token=d.binding
         WHERE m.id=? AND m.dest=? AND m.parent IS NULL AND m.route<>'silent' AND m.seq>n.after_seq
           AND d.grant_id=? AND d.binding=? AND d.recipient='lead'
           AND d.source='operator' AND d.source_binding=?)",
        params![
            id,
            lead.address,
            lead.project,
            lead.binding,
            op.id.to_string()
        ],
        |r| r.get(0),
    )?;
    ensure!(owned, INVALID);
    Ok(Some(Receipt {
        message_id: id,
        at_ms: at,
        route: status::code(&raw).to_owned(),
    }))
}

pub(super) fn lookup(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
) -> Result<Option<Receipt>> {
    let key = key(id)?;
    let db = fixed(profile, ops, lead)?;
    existing(&db, lead, &key)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReceiptState {
    #[default]
    Unknown,
    Unread,
    Read,
    Replied,
}

// Status and the workbench share one read-only snapshot. A protocol route
// describes the original transport and never proves a personal receipt.
pub(super) fn projected_receipts(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    tickets: std::collections::BTreeSet<Uuid>,
) -> Result<std::collections::BTreeMap<Uuid, (Receipt, ReceiptState)>> {
    let db = fixed(profile, ops, lead)?;
    let tx = db.conn.unchecked_transaction()?;
    let mut result = std::collections::BTreeMap::new();
    let mut query = tx.prepare(
        "SELECT m.read_at IS NOT NULL, EXISTS(
            SELECT 1 FROM messages r WHERE r.parent=m.id AND r.seq>m.seq
             AND r.sender=m.dest AND r.dest=m.sender)
         FROM messages m WHERE m.id=? AND m.request_key=? AND m.dest=?",
    )?;
    for ticket in tickets {
        let Ok(k) = key(&ticket.to_string()) else {
            continue;
        };
        // Reuse the original operator, grant, kind, role, epoch and ID
        // checks. An invalid ticket cannot supply evidence to another row.
        let Ok(Some(receipt)) = existing(&db, lead, &k) else {
            continue;
        };
        let state = query
            .query_row(params![receipt.message_id, k, lead.address], |row| {
                Ok(match (row.get::<_, bool>(0)?, row.get::<_, bool>(1)?) {
                    (_, true) => ReceiptState::Replied,
                    (true, false) => ReceiptState::Read,
                    (false, false) => ReceiptState::Unread,
                })
            })
            .unwrap_or_default();
        result.insert(ticket, (receipt, state));
    }
    drop(query);
    tx.commit()?;
    ensure!(recipient(profile, ops)? == *lead, BLOCKED);
    Ok(result)
}

pub(super) fn send(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
    text: &str,
    at: i64,
) -> Result<Receipt> {
    let root = Library::new(None)
        .and_then(|lib| lib.resolve(&ops.project))
        .map_err(|e| target_error(profile, ops, e))?;
    match crate::global::enrollment_lock(&root) {
        Ok(enrollment) => send_locked(profile, ops, lead, id, text, at, vec![enrollment]),
        Err(error) => {
            lookup(profile, ops, lead, id)?.ok_or_else(|| Reason::Unavailable.wrap(error))
        }
    }
}

/// Recheck the same ticket after the monitor verified the source evidence.
/// The caller transfers the original operations-project lock first,
/// followed by the other source enrollment locks.
pub(super) fn send_locked(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
    text: &str,
    at: i64,
    enrollment: Vec<std::fs::File>,
) -> Result<Receipt> {
    if enrollment.is_empty() {
        return Err(Reason::Unavailable.wrap(anyhow::anyhow!(BLOCKED)));
    }
    submit(profile, ops, lead, id, text, at, enrollment).map_err(|e| Reason::Unavailable.wrap(e))
}

fn submit(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
    text: &str,
    at: i64,
    enrollment: Vec<std::fs::File>,
) -> Result<Receipt> {
    let key = key(id)?;
    let root = Library::new(None)?
        .resolve(&ops.project)
        .map_err(|e| target_error(profile, ops, e))?;
    // Even when local admission is busy, an original ticket still takes
    // precedence. Never retry a write just to obtain the missing receipt.
    let _gate = match team::gate(&root, false) {
        Ok(gate) => gate,
        Err(e) => return lookup(profile, ops, lead, id)?.ok_or(e),
    };
    let checked = fixed(profile, ops, lead)?;
    if checked.root != root {
        return Err(Reason::Invalid.wrap(anyhow::anyhow!(BLOCKED)));
    }
    if let Some(receipt) = existing(&checked, lead, &key)? {
        return Ok(receipt);
    }
    // An event in a different, replaced, closed or disabled configuration
    // is not an instruction to enqueue anything, even with a valid seat.
    let state = read(profile)?.ok_or_else(|| Reason::Invalid.wrap(anyhow::anyhow!(BLOCKED)))?;
    if state.target != *ops || !active(&state, lead, id) {
        return Err(Reason::Invalid.wrap(anyhow::anyhow!(BLOCKED)));
    }
    let mut db = Store::open_registered(&root)?;
    let op =
        team::operator_id(&db)?.ok_or_else(|| Reason::Invalid.wrap(anyhow::anyhow!(BLOCKED)))?;
    let dest: Peer = lead.address.parse()?;
    registered(profile, &root, ops)?;
    let result =
        mailbox::send_escalation(&mut db, op, dest, text.to_owned(), key.clone(), enrollment);
    reconcile(result, existing(&db, lead, &key), at)
}

// Positive evidence of the original wins over a lost or ambiguous result.
// Only a failed pre-commit call plus a successful empty lookup can retain
// a retryable local error. Failed reconciliation is never proof of absence.
fn reconcile(result: Result<Value>, original: Result<Option<Receipt>>, at: i64) -> Result<Receipt> {
    match original {
        Ok(Some(mut receipt)) => {
            if let Ok(v) = result {
                if v["id"] != receipt.message_id {
                    return Err(Reason::Conflict.wrap(anyhow::anyhow!(INVALID)));
                }
                if v["duplicate"] == false {
                    receipt.at_ms = at;
                }
            }
            Ok(receipt)
        }
        Ok(None) => match result {
            Ok(_) => Err(Reason::Unknown.wrap(anyhow::anyhow!(INVALID))),
            Err(e) => Err(Reason::Unavailable.wrap(e)),
        },
        Err(e) if cause(&e) == "ticket_conflict" => Err(e),
        Err(e) => Err(Reason::Unknown.wrap(e)),
    }
}

fn active(state: &State, lead: &Target, batch: &str) -> bool {
    valid_id(batch)
        && state
            .last
            .as_ref()
            .and_then(|s| s.escalation.as_ref())
            .is_some_and(|book| book.allows(batch, lead))
}

// The recovery worker is allowed to retry only proven non-submissions.
pub(crate) fn retry_allowed(db: &Store, dest: Peer, id: &str) -> Result<bool> {
    let Some(request) = db
        .conn
        .query_row(
            "SELECT request_key FROM messages m WHERE m.id=? AND m.dest=?
             AND m.read_at IS NULL AND m.route NOT IN ('silent','delivery_unknown')
             AND NOT EXISTS(SELECT 1 FROM messages a WHERE a.parent=m.id)",
            params![id, dest.to_string()],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
    else {
        return Ok(false);
    };
    let Some(batch) = request.strip_prefix(PREFIX) else {
        return Ok(false);
    };
    let profile = Profile::discover()?;
    let Some(state) = read(&profile)? else {
        return Ok(false);
    };
    if failure::recheck(registered(&profile, &db.root, &state.target))?.is_none() {
        return Ok(false);
    }
    let Some(lead) = failure::recheck(recipient(&profile, &state.target))? else {
        return Ok(false);
    };
    if lead.address != dest.to_string() || !active(&state, &lead, batch) {
        return Ok(false);
    }
    Ok(failure::recheck(existing(db, &lead, &request))?
        .flatten()
        .is_some_and(|r| r.message_id == id && status::get(&r.route).phase != "unknown"))
}
