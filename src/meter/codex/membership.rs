//! Narrow read-only proof for a manually bound, multi-root Codex session.
//! The project cannot confer this permission by editing its own database.
use super::Issue;
use crate::{
    codex_presence::{self, MeterSource},
    codex_status::Observation,
    desktop_project::{display, matches_root, same_id},
    global::Profile,
    identity::{Host, Peer},
    meter::Scope,
    native_roles, routing,
    store::{Store, now},
    team,
    team_registry::Provision,
};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error, IgnoredAny, MapAccess, Visitor},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fmt,
    marker::PhantomData,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// Preserve duplicate keys and reject alias spellings of the target UUID.
// Only the selected value is materialized; other assignments are ignored.
struct Select<'a, T>(&'a str, PhantomData<T>);
impl<'de, T: Deserialize<'de>> Visitor<'de> for Select<'_, T> {
    type Value = T;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("one exact desktop mapping")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<T, M::Error> {
        let mut selected = None;
        while let Some(key) = map.next_key::<String>()? {
            let normalized = key.trim();
            if same_id(normalized, self.0) || normalized.eq_ignore_ascii_case(self.0) {
                if key != self.0 || selected.is_some() {
                    return Err(M::Error::custom("ambiguous assignment"));
                }
                selected = Some(map.next_value()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        selected.ok_or_else(|| M::Error::custom("missing assignment"))
    }
}

fn setting(db: &Connection, key: &str) -> Result<String> {
    let mut st = db.prepare(
        "SELECT CASE WHEN typeof(value)='text' AND length(CAST(value AS BLOB))<=16777216
                THEN value END FROM settings
         WHERE scope='global' COLLATE BINARY AND key=? COLLATE BINARY LIMIT 2",
    )?;
    let mut rows = st.query([key])?;
    let value = rows.next()?.context("missing setting")?.get(0)?;
    ensure!(rows.next()?.is_none(), "ambiguous setting");
    Ok(value)
}

fn selected<T: DeserializeOwned>(db: &Connection, key: &str, id: &str) -> Result<T> {
    let raw = setting(db, key)?;
    let mut de = serde_json::Deserializer::from_str(&raw);
    let value = de.deserialize_map(Select(id, PhantomData))?;
    de.end()?;
    Ok(value)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Assignment {
    project_kind: String,
    project_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: String,
    root_paths: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct Link(#[serde(deserialize_with = "super::object")] Assignment);
#[derive(Deserialize)]
struct Local(#[serde(deserialize_with = "super::object")] Project);

fn project(db: &Connection, root: &Path, cwd: &Path, peer: Peer) -> Result<String> {
    // All four facts must agree in one read transaction. This is not the
    // old migration writer and does not require an active migration marker.
    let tx = db.unchecked_transaction()?;
    ensure!(
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='settings')",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "unsupported desktop settings"
    );
    let thread = peer.id.to_string();
    let Link(link) = selected(&tx, "thread-project-assignments", &thread)?;
    let host: String = selected(&tx, "thread-project-membership-host-ids", &thread)?;
    let unassigned: Vec<String> = serde_json::from_str(&setting(&tx, "projectless-thread-ids")?)?;
    ensure!(
        host == "local"
            && link.project_kind == "local"
            && !unassigned.iter().any(|id| same_id(id.trim(), &thread)),
        "not a local assignment"
    );
    let id = link.project_id;
    ensure!(
        (1..=256).contains(&id.len())
            && !matches!(id.as_str(), "." | "..")
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
        "invalid desktop project"
    );
    let Local(project) = selected(&tx, "local-projects", &id)?;
    ensure!(id == project.id, "project identity changed");
    let mut roots = HashSet::new();
    let mut exact = false;
    let mut ancestor = false;
    for path in &project.root_paths {
        // No filesystem access to a path from the desktop mapping. Only the
        // two roots derived from trusted, locally checked parents can match.
        let mut key = display(path)?;
        if !key.starts_with('/') {
            key.make_ascii_lowercase();
        }
        ensure!(roots.insert(key), "duplicate workspace root");
        exact |= matches_root(root, path);
        ancestor |= matches_root(cwd, path);
    }
    ensure!(exact && ancestor, "desktop workspace roots disagree");
    tx.commit()?;
    Ok(id)
}

fn independent(dir: &Path, root: &Path) -> bool {
    !dir.ancestors().any(|p| matches_root(root, p))
}

fn assignment(scope: &Scope, peer: Peer) -> Result<(String, i64)> {
    let db = Store::inspect(&scope.root)?;
    let tx = db.conn.unchecked_transaction()?;
    let (spec, _) = team::require_active(&db)?;
    let pins = native_roles::pins(&tx)?;
    let mut matching = pins.iter().filter(|pin| pin.peer == peer);
    let pin = matching.next().context("missing desktop pin")?;
    ensure!(
        matching.next().is_none()
            && pin.bound > 0
            && pin.bound <= now()
            && Uuid::parse_str(&pin.token).is_ok_and(|id| !id.is_nil())
            && !team::managed(&db, peer)?,
        "invalid desktop binding"
    );
    let role = spec
        .members
        .iter()
        .find(|m| m.role == pin.role)
        .context("missing role")?;
    ensure!(
        role.provision != Provision::Desktop
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host='codex'
                    AND source='hook' AND lifecycle IN ('active','idle','present'))",
                [peer.to_string()],
                |r| r.get::<_, bool>(0)
            )?,
        "not an existing hook registration"
    );
    // Apply all existing registration/managed checks, without promoting an
    // ancestor to an eligible native wake. Ended peers do not qualify.
    native_roles::validate_observed(&tx, role, peer, Observation::Unchanged)?;
    tx.commit()?;
    Ok((pin.token.clone(), pin.bound))
}

fn unique_registration(profile: &Profile, scope: &Scope, peer: Peer, base: &Path) -> Result<()> {
    let (grants, invalid) = profile.registrations()?;
    ensure!(invalid == 0, "ambiguous registrations");
    for other in grants {
        if other.id == scope.grant {
            continue;
        }
        // Exact-address metadata only. Never select mail, other addresses,
        // team instructions, titles or activity from another project.
        ensure!(
            independent(base, &other.root)
                && profile.checked_root(&other.root)? == other.root
                && profile.registered_id(&other.root).as_deref() == Some(&other.id),
            "unverifiable registration"
        );
        let db = Store::inspect(&other.root)?;
        db.conn.busy_timeout(std::time::Duration::ZERO)?;
        let tx = db.conn.unchecked_transaction()?;
        let address = peer.to_string();
        let hooked = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND source='hook')",
            [&address],
            |r| r.get::<_, bool>(0),
        )?;
        ensure!(!hooked, Issue::Conflict);
        for (table, col) in [
            ("hiai_native_roles", "address"),
            ("hiai_team_bindings", "address"),
            ("hiai_team_owned", "address"),
            ("hiai_team_steps", "peer"),
        ] {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=? AND type='table')",
                [table],
                |r| r.get::<_, bool>(0),
            )? {
                let used = tx.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {col}=?)"),
                    [&address],
                    |r| r.get::<_, bool>(0),
                )?;
                ensure!(!used, Issue::Conflict);
            }
        }
    }
    Ok(())
}

pub(super) fn verify(
    root: &Path,
    peer: Peer,
    source: &MeterSource,
    cwd: &Path,
    file_id: &str,
) -> Result<[u8; 32]> {
    let scope = Scope::open(root)?;
    let profile = Profile::discover()?;
    let private = routing::local_root(profile.user_files()).context("missing profile")?;
    ensure!(
        independent(&source.base, &scope.root)
            && independent(&private, &scope.root)
            && profile.hooks_ok(&scope.root, Host::Codex),
        "untrusted meter profile"
    );
    let (token, bound) = assignment(&scope, peer)?;
    let id = codex_presence::meter_settings(&source.base, |db| project(db, &scope.root, cwd, peer))
        .map_err(|_| Issue::Membership)?;
    unique_registration(&profile, &scope, peer, &source.base)?;
    scope.validate()?;
    // Opaque in-memory proof. A replacement source or changed membership
    // must not make an old ledger look like verified current observations.
    let key = serde_json::to_vec(&(
        "desktop-bound-v1",
        scope.grant,
        scope.root,
        peer.id,
        token,
        bound,
        id,
        cwd,
        &source.origin,
        &source.file,
        file_id,
    ))?;
    Ok(Sha256::digest(key).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_local_desktop_mapping_cannot_be_aliased_or_repeated() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cwd = tmp.path();
        let root = cwd.join("fixture");
        let peer = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        let id = peer.id.to_string();
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE settings(scope TEXT, key TEXT, value TEXT)")?;
        let set = |name: &str, raw: String| -> Result<()> {
            db.execute("DELETE FROM settings WHERE key=?", [name])?;
            db.execute("INSERT INTO settings VALUES('global',?,?)", [name, &raw])?;
            Ok(())
        };
        let assignment = "thread-project-assignments";
        let link = json!({"projectKind":"local","projectId":"fixture"});
        let original = json!({(&id):link}).to_string();
        let verify = || project(&db, &root, cwd, peer);
        set(assignment, original.clone())?;
        set(
            "thread-project-membership-host-ids",
            json!({(&id):"local"}).to_string(),
        )?;
        set("projectless-thread-ids", "[]".into())?;
        set(
            "local-projects",
            json!({"fixture":{"id":"fixture","rootPaths":[cwd,root,cwd.join("other")]}})
                .to_string(),
        )?;
        assert_eq!(verify()?, "fixture");
        for raw in [
            format!(r#"{{"{id}":{link},"{id}":{link}}}"#),
            json!({(&id):link,(peer.id.simple().to_string()):link}).to_string(),
            json!({(&id):["local","fixture"]}).to_string(),
            json!({(&id):{"projectKind":"remote","projectId":"fixture"}}).to_string(),
        ] {
            set(assignment, raw)?;
            assert!(verify().is_err());
        }
        set(assignment, original)?;
        db.execute(
            "INSERT INTO settings SELECT * FROM settings WHERE key=?",
            [assignment],
        )?;
        assert!(verify().is_err());
        Ok(())
    }
}
