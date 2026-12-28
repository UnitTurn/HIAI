//! A SessionEnd is a hook observation, not a deletion. Project grants and
//! persisted thread identity are required independently of runtime hints.
use crate::{
    codex_presence::{self, Presence},
    global::Profile,
    identity::{Host, Peer},
    routing, setup,
    store::{Session, Store},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Observation {
    #[default]
    Unchanged,
    Sleeping,
    Resident,
    Invalid,
}

impl Observation {
    pub(crate) fn recoverable(self) -> bool {
        matches!(self, Self::Sleeping | Self::Resident)
    }

    pub(crate) fn display(self, last_hook: &str) -> &str {
        match self {
            Self::Sleeping => "sleeping",
            Self::Resident if last_hook == "ended" => "present",
            Self::Invalid => "ended",
            _ => last_hook,
        }
    }
}

fn hooked(root: &Path) -> bool {
    routing::from_dir(root).as_deref() == Some(root)
        && (Profile::discover().is_ok_and(|p| p.still_enabled(root, Host::Codex))
            || setup::has_project_handlers(root, Host::Codex))
}

// This also applies to a raw UUID, which bypasses role lookup. In particular,
// a managed peer that once ran a hook must never become a native wake target.
pub(crate) fn registered(conn: &Connection, peer: Peer) -> Result<Option<String>> {
    if peer.host != Host::Codex || peer.id.is_nil() {
        return Ok(None);
    }
    let address = peer.to_string();
    let state: Option<String> = conn
        .query_row(
            "SELECT lifecycle FROM peers WHERE address=? AND host='codex' AND source='hook'
         AND lifecycle IN ('present','idle','ended')",
            [&address],
            |r| r.get(0),
        )
        .optional()?;
    if state.is_none() {
        return Ok(None);
    }
    for (table, col) in [
        ("hiai_team_owned", "address"),
        ("hiai_team_bindings", "address"),
        ("hiai_team_steps", "peer"),
    ] {
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
            [table],
            |r| r.get::<_, bool>(0),
        )? && conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {col}=?)"),
            [&address],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
    }
    Ok(state)
}

pub(crate) fn observe_many(
    root: &Path,
    conn: &Connection,
    peers: &[Peer],
) -> Result<Vec<Observation>> {
    let mut result = vec![Observation::Unchanged; peers.len()];
    if !peers.iter().any(|p| p.host == Host::Codex) {
        return Ok(result);
    }
    let mut eligible = Vec::new();
    let mut positions = Vec::new();
    for (i, &peer) in peers.iter().enumerate() {
        if let Some(state) = registered(conn, peer)? {
            eligible.push(peer);
            positions.push((i, state));
        }
    }
    if eligible.is_empty() || !hooked(root) {
        return Ok(result);
    }
    let indexed = if eligible.len() == 1 {
        vec![codex_presence::inspect(root, eligible[0])]
    } else {
        codex_presence::inspect_many(root, &eligible)
    };
    for (((i, state), peer), evidence) in positions.into_iter().zip(eligible).zip(indexed) {
        result[i] = match evidence {
            Presence::Eligible => match codex_presence::resident(peer) {
                Some(true) => Observation::Resident,
                Some(false) => Observation::Sleeping,
                // Without a writer hint only a real SessionEnd is positive
                // evidence of an unload. Never upgrade a merely idle peer.
                None if state == "ended" => Observation::Sleeping,
                None => Observation::Unchanged,
            },
            Presence::Invalid => Observation::Invalid,
            Presence::Unknown => Observation::Unchanged,
        };
    }
    Ok(result)
}

pub(crate) fn observe(root: &Path, conn: &Connection, peer: Peer) -> Result<Observation> {
    Ok(observe_many(root, conn, &[peer])?[0])
}

pub(crate) fn sessions(db: &Store) -> Result<Vec<Session>> {
    let mut rows = db.sessions()?;
    let mut positions = Vec::new();
    let mut peers = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.source == "hook"
            && row.lifecycle != "active"
            && let Ok(peer) = row.address.parse::<Peer>()
            && peer.host == Host::Codex
        {
            peers.push(peer);
            positions.push(i);
        }
    }
    for (i, observed) in positions
        .into_iter()
        .zip(observe_many(&db.root, &db.conn, &peers)?)
    {
        rows[i].lifecycle = observed.display(&rows[i].lifecycle).to_owned();
    }
    Ok(rows)
}

/// Retain the pin token across the native preflight, never just a role name.
pub(crate) fn pinned(conn: &Connection, peer: Peer) -> Result<Option<String>> {
    if !crate::native_roles::installed(conn)? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT token FROM hiai_native_roles WHERE address=?",
            params![peer.to_string()],
            |r| r.get(0),
        )
        .optional()?)
}
