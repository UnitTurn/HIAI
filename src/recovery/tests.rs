//! Cross-module recovery tests use only local disposable stores.
use super::*;
use crate::store::{Outgoing, Route};

#[test]
fn role_ticket_does_not_follow_a_replaced_binding_or_become_direct() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Store::open(dir.path())?;
    let operator = team::bootstrap(&db)?;
    let target = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    db.register(target, "idle", "hook")?;
    let spec = team::write_config(
        &db.root,
        None,
        "version=1\n[team]\nname='test'\n[[members]]\nrole='audit'\nharness='agy'\nmode='existing'\ninstructions='fixture'\n",
    )?;
    let pin = Uuid::new_v4().to_string();
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision='test',spec=?1,published_ms=10 WHERE singleton=1",
        [serde_json::to_string(&spec)?],
    )?;
    db.conn.execute(
        "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token)
        VALUES('audit',?1,10,0,?2)",
        params![target.to_string(), pin],
    )?;
    let (m, _) = db.record(Outgoing {
        from: operator,
        to: target,
        body: "fixture",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    assert_eq!(db.plan(&m, target, false)?, Route::Native);
    assert_eq!(binding(&db, &m.id, target)?.as_deref(), Some(pin.as_str()));
    let new_pin = Uuid::new_v4().to_string();
    db.conn
        .execute("UPDATE hiai_native_roles SET token=?", [&new_pin])?;
    assert_ne!(binding(&db, &m.id, target)?, Some(pin));
    db.conn
        .execute("UPDATE hiai_native_roles SET after_seq=1", [])?;
    assert!(binding(&db, &m.id, target)?.is_none());
    db.conn.execute("DELETE FROM hiai_native_roles", [])?;
    assert!(binding(&db, &m.id, target)?.is_none());
    Ok(())
}

#[test]
fn contention_survives_error_context_without_masking_non_lock_errors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Store::open(dir.path())?;
    let _held = team::gate(&db.root, true)?;
    let lock_error = team::gate(&db.root, false).unwrap_err();
    assert!(contended(&lock_error));
    let second = Store::open_registered(&db.root)?;
    second.conn.busy_timeout(Duration::ZERO)?;
    db.conn.execute_batch("BEGIN IMMEDIATE")?;
    let sqlite_error = second.conn.execute_batch("BEGIN IMMEDIATE").unwrap_err();
    assert!(contended(
        &anyhow::Error::from(sqlite_error).context("test")
    ));
    assert!(!contended(&anyhow::anyhow!("inactive binding")));
    Ok(())
}

#[test]
fn only_original_direct_peers_remain_eligible_without_a_team() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Store::open(dir.path())?;
    let target = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    let from = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    db.register(from, "active", "hook")?;
    db.register(target, "idle", "hook")?;
    let (m, _) = db.record(Outgoing {
        from,
        to: target,
        body: "fixture",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    assert_eq!(binding(&db, &m.id, target)?, Some(target.id.to_string()));
    db.register(target, "ended", "hook")?;
    assert!(binding(&db, &m.id, target)?.is_none());
    Ok(())
}
