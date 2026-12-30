use super::*;
use tempfile::tempdir;

#[test]
fn business_dash_is_literal_and_correlated_reply_is_idempotent() -> Result<()> {
    let home = tempdir()?;
    let mut db = Store::open(home.path())?;
    let a = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    let b = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    db.register(a, "present", "hook")?;
    db.register(b, "present", "hook")?;
    let literal = || Text {
        text: "-".into(),
        key: Some("business-dash".into()),
        no_push: true,
        ..Default::default()
    };
    let first = send(&mut db, a, b, literal(), None, 0, None)?;
    let id = first["id"].as_str().unwrap();
    assert_eq!(db.get(b, id)?.body, "-");
    assert!(db.get(b, id)?.read_ms.is_none());
    let duplicate = send(&mut db, a, b, literal(), None, 0, None)?;
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["id"], id);
    let answer = send(&mut db, b, a, literal(), Some(id.to_owned()), 0, None)?;
    let row = db.get(b, id)?;
    assert_eq!(row.reply_id.as_deref(), answer["id"].as_str());
    assert!(row.read_ms.is_some());
    let repeated = send(&mut db, b, a, literal(), Some(id.to_owned()), 0, None)?;
    assert_eq!(repeated["duplicate"], true);
    assert_eq!(answer["id"], repeated["id"]);
    assert_eq!(db.get(b, id)?.read_ms, row.read_ms);
    assert_eq!(db.get(a, answer["id"].as_str().unwrap())?.body, "-");
    Ok(())
}

#[test]
fn invalid_policy_never_opens_input_or_registers_a_waiter() -> Result<()> {
    let dir = tempdir()?;
    let mut db = Store::open(dir.path())?;
    let a = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    let b = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    db.register(a, "present", "hook")?;
    db.register(b, "present", "hook")?;
    let invalid = Text {
        text: "-".into(),
        silent: true,
        kind: Some(Kind::Task),
        ..Default::default()
    };
    assert!(
        addressed(
            &mut db,
            Origin::Native(a),
            a,
            &b.to_string(),
            invalid,
            1,
            |_| panic!("invalid message asked for input")
        )
        .is_err()
    );
    assert!(db.inbox(b, true)?.is_empty());
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM receivers", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}
