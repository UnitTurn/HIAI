//! A health escalation is an operator alert addressed to one pinned desktop.
//! The caller durably records both targets and its event UUID before calling.
use super::*;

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
    ensure!(valid_id(id), INVALID);
    Ok(format!("{PREFIX}{id}"))
}

fn checked(profile: &Profile, ops: &Target) -> Result<(Store, Target)> {
    let db = target_store(profile, ops)?;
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
        .map_err(|_| anyhow::anyhow!(BLOCKED))
}

fn fixed(profile: &Profile, ops: &Target, lead: &Target) -> Result<Store> {
    let (db, current) = checked(profile, ops).map_err(|_| anyhow::anyhow!(BLOCKED))?;
    ensure!(current == *lead, BLOCKED);
    Ok(db)
}

// An existing key with an inconsistent target is an error, never absence.
// Do not load the body or infer acceptance from a read or a later reply.
fn existing(db: &Store, lead: &Target, key: &str) -> Result<Option<Receipt>> {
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
    existing(&db, lead, &key).map_err(|_| anyhow::anyhow!(INVALID))
}

pub(super) fn send(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
    text: &str,
    at: i64,
) -> Result<Receipt> {
    submit(profile, ops, lead, id, text, at)
        .map_err(|_| anyhow::anyhow!("升级告警投递或归属未确认"))
}

fn submit(
    profile: &Profile,
    ops: &Target,
    lead: &Target,
    id: &str,
    text: &str,
    at: i64,
) -> Result<Receipt> {
    let key = key(id)?;
    let root = Library::new(None)?.resolve(&ops.project)?;
    let enrollment = crate::global::enrollment_lock(&root)?;
    let _gate = team::gate(&root, false)?;
    let checked = fixed(profile, ops, lead)?;
    ensure!(checked.root == root, BLOCKED);
    if let Some(receipt) = existing(&checked, lead, &key)? {
        return Ok(receipt);
    }
    // An event in a different, replaced, closed or disabled configuration
    // is not an instruction to enqueue anything, even with a valid seat.
    let state = read(profile)?.context(BLOCKED)?;
    ensure!(state.target == *ops && active(&state, lead, id), BLOCKED);
    let mut db = Store::open_registered(&root)?;
    let op = team::operator_id(&db)?.context(BLOCKED)?;
    let dest: Peer = lead.address.parse()?;
    ensure!(
        profile.registered_id(&root).as_ref() == Some(&lead.project),
        BLOCKED
    );
    let result =
        mailbox::send_escalation(&mut db, op, dest, text.to_owned(), key.clone(), enrollment);
    // A post-commit error still leaves the persistent ticket authoritative.
    let mut receipt = existing(&db, lead, &key)?.context(INVALID)?;
    if let Ok(v) = result {
        ensure!(v["id"] == receipt.message_id, INVALID);
        if v["duplicate"] == false {
            receipt.at_ms = at;
        }
    }
    Ok(receipt)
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
    if profile.registered_id(&db.root).as_ref() != Some(&state.target.project) {
        return Ok(false);
    }
    let Ok(lead) = recipient(&profile, &state.target) else {
        return Ok(false);
    };
    if lead.address != dest.to_string() || !active(&state, &lead, batch) {
        return Ok(false);
    }
    Ok(existing(db, &lead, &request)
        .ok()
        .flatten()
        .is_some_and(|r| r.message_id == id && status::get(&r.route).phase != "unknown"))
}
