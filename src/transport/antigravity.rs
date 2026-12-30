//! The selected desktop hub and metadata lookup must agree with the target.
//! The command accepts only a generated reference; a hook expands it locally.
use super::{NativeOutcome, Origin, Peer, Store, child::Receipt, send_reference};

pub(super) const API: Receipt = Receipt {
    kind: "Antigravity AgentAPI",
    accepted: "agentapi_accepted",
    matches: crate::agy::send_confirmed,
};

pub(super) fn submit(
    db: &Store,
    ids: &[String],
    to: Peer,
    origin: Origin,
    hooked: bool,
) -> NativeOutcome {
    send_reference(db, ids, to, origin, hooked, API, |cue| {
        let project = crate::desktop::association(db, to)?;
        crate::agy::send_command(to, cue, project.as_ref().and_then(|p| p["id"].as_str()))
    })
}
