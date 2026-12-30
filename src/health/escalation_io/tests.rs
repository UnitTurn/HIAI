use super::*;
use fixture::{isolated, project};

fn state(p: &Profile, ops: &Target, lead: &Target, id: &str, stage: &str) -> Result<()> {
    let book: escalation::Book = serde_json::from_value(json!({
        "last_hour_ms":1,"incidents":[{
            "id":Uuid::new_v4(),"lead":lead,"project":ops.project,"code":"backlog","count":1,
            "rows":[[1,0]],"hourly":[1],"rounds":2,"first_ms":1,"last_ms":2,
            "closed_ms":null,"state":stage,"reason":"persistent","ticket":id,
            "route":null,"message":null
        }]
    }))?;
    let value = State {
        version: 1,
        target: ops.clone(),
        from_ms: 1,
        board_port: None,
        last: Some(Snapshot {
            checked_ms: 2,
            escalation: Some(book),
            ..Default::default()
        }),
        pending: None,
        receipt: None,
        blocked: false,
    };
    p.save_health(&serde_json::to_vec(&value)?, false)?;
    Ok(())
}
fn count(db: &Store) -> Result<i64> {
    Ok(db
        .conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))?)
}

#[test]
fn two_rounds_restart_and_answer_keep_one_original_alert() -> Result<()> {
    isolated(
        "health::escalation_io::tests::two_rounds_restart_and_answer_keep_one_original_alert",
        |p, work| {
            let (mut db, ops, lead) = project(p, &work.join("ops"), "lead")?;
            let start = now() - 3 * HOUR;
            let mut runtime = State {
                version: 1,
                target: ops.clone(),
                from_ms: start,
                board_port: None,
                last: None,
                pending: None,
                receipt: None,
                blocked: false,
            };
            let mut observe = |at, activity| {
                let mut snapshot = Snapshot {
                    checked_ms: at,
                    ..Default::default()
                };
                snapshot.issue(Some(&ops.project), Code::Backlog, 1);
                snapshot
                    .evidence
                    .insert((ops.project.clone(), Code::Backlog), vec![(41, 0)]);
                escalation::plan(p, &runtime, &mut snapshot, activity);
                runtime.last = Some(snapshot);
                runtime
                    .last
                    .as_ref()
                    .unwrap()
                    .escalation
                    .as_ref()
                    .unwrap()
                    .pending()
            };
            assert!(!observe(start + HOUR, false));
            assert!(!observe(start + HOUR + 100, true));
            assert!(!observe(start + HOUR + 200, false));
            assert!(observe(start + 2 * HOUR, false));
            assert_eq!(count(&db)?, 0);
            let pending = serde_json::to_vec(&runtime)?;
            p.save_health(&pending, false)?;
            escalation::flush(p, &mut runtime)?;
            assert_eq!(count(&db)?, 1);
            let (id, request, original): (String, String, String) =
                db.conn
                    .query_row("SELECT id,request_key,route FROM messages", [], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?;
            assert_eq!(original, "hook_pending");
            assert!(request.starts_with(PREFIX));
            let notice = db.get(lead, &id)?;
            assert!(!notice.body.contains(&ops.address) && !notice.body.contains(&ops.project));
            assert_ne!(notice.sender, ops.address);
            db.conn.execute(
                "UPDATE messages SET route='delivery_unknown',notice_at=created WHERE id=?",
                [&id],
            )?;
            // Roll back only our synthetic health file to the durable intent,
            // as after death between mailbox commit and saving the receipt.
            p.save_health(&pending, false)?;
            let mut restart = read(p)?.unwrap();
            escalation::flush(p, &mut restart)?;
            assert_eq!(count(&db)?, 1);
            assert_eq!(db.get(lead, &id)?.route, "delivery_unknown");
            let op = team::operator_id(&db)?.unwrap();
            let answer = || Text {
                text: "private-fixture-reply".into(),
                no_push: true,
                ..Default::default()
            };
            let first = mailbox::send(&mut db, lead, op, answer(), Some(id.clone()), 0, None)?;
            let repeated = mailbox::send(&mut db, lead, op, answer(), Some(id.clone()), 0, None)?;
            assert_eq!(first["id"], repeated["id"]);
            assert_eq!(repeated["duplicate"], true);
            assert_eq!(count(&db)?, 2);
            p.save_health(&pending, false)?;
            let mut restored = read(p)?.unwrap();
            escalation::flush(p, &mut restored)?;
            let row = db.get(lead, &id)?;
            assert_eq!(row.route, "delivery_unknown");
            assert!(row.read_ms.is_some());
            assert_eq!(row.reply_id.as_deref(), first["id"].as_str());
            assert!(!retry_allowed(&db, lead, &id)?);
            let report = scan::collect(p, start, now() + 2 * HOUR, None, None, Mode::Standard)?;
            assert!(
                !report
                    .issues
                    .iter()
                    .any(|i| matches!(i.code, Code::Backlog | Code::Delivery | Code::Duplicate))
            );
            assert_eq!(count(&db)?, 2);
            Ok(())
        },
    )
}

#[test]
fn exact_target_or_blocked() -> Result<()> {
    isolated(
        "health::escalation_io::tests::exact_target_or_blocked",
        |p, work| {
            let (db, ops, peer) = project(p, &work.join("main"), "lead")?;
            let (_, other_ops, _) = project(p, &work.join("other"), "lead")?;
            let lead = recipient(p, &ops)?;
            assert_eq!(lead.address, peer.to_string());
            assert_eq!(lead.project, ops.project);
            assert!(recipient(p, &lead).is_err());
            let id = Uuid::new_v4().to_string();
            state(p, &ops, &lead, &id, "pending")?;
            let lock = crate::global::enrollment_lock(&db.root)?;
            assert!(send(p, &ops, &lead, &id, "blocked", now()).is_err());
            assert_eq!(count(&db)?, 0);
            drop(lock);
            assert!(send(p, &other_ops, &lead, &id, "foreign", now()).is_err());
            let other_lead = recipient(p, &other_ops)?;
            assert!(send(p, &ops, &other_lead, &id, "foreign", now()).is_err());
            assert!(send(p, &other_ops, &other_lead, &id, "foreign", now()).is_err());
            for bad in ["invalid", "00000000-0000-0000-0000-000000000000"] {
                assert!(send(p, &ops, &lead, bad, "bad", now()).is_err());
            }
            db.conn.execute(
                "UPDATE peers SET source='cli' WHERE address=?",
                [&lead.address],
            )?;
            assert!(recipient(p, &ops).is_err());
            db.register(peer, "active", "hook")?;
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            assert!(lookup(p, &ops, &lead, &id).is_err());
            let replacement = recipient(p, &ops)?;
            assert_ne!(lead.binding, replacement.binding);
            assert!(send(p, &ops, &replacement, &id, "stale", now()).is_err());
            assert!(send(p, &ops, &lead, &id, "stale", now()).is_err());
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='ops'",
                [Uuid::new_v4().to_string()],
            )?;
            assert!(recipient(p, &ops).is_err());
            assert_eq!(count(&db)?, 0);
            let (_, alias, _) = project(p, &work.join("alias"), "other")?;
            assert!(recipient(p, &alias).is_err(), "display title is not @lead");
            Ok(())
        },
    )
}

#[test]
fn committed_alert_is_never_resubmitted_or_misclassified() -> Result<()> {
    isolated(
        "health::escalation_io::tests::committed_alert_is_never_resubmitted_or_misclassified",
        |p, work| {
            let (db, ops, peer) = project(p, &work.join("ops"), "lead")?;
            let lead = recipient(p, &ops)?;
            let id = Uuid::new_v4().to_string();
            state(p, &ops, &lead, &id, "pending")?;
            assert!(lookup(p, &ops, &lead, &id)?.is_none());
            let sent = send(p, &ops, &lead, &id, "fixture alert", now())?;
            assert_eq!(sent.route, "hook_pending");
            let db = Store::open_registered(&db.root)?;
            assert_eq!(count(&db)?, 1);
            let msg = db.get(peer, &sent.message_id)?;
            assert_eq!(msg.kind, Kind::Alert);
            assert!(!msg.silent && msg.read_ms.is_none());
            assert!(retry_allowed(&db, peer, &msg.id)?);
            let expected = key(&id)?;
            assert_eq!(
                db.conn.query_row(
                    "SELECT request_key FROM messages WHERE id=?",
                    [&msg.id],
                    |r| r.get::<_, String>(0)
                )?,
                expected
            );
            for code in [
                "stored",
                "pushing",
                "retry_pending",
                "delivery_unknown",
                "push_failed",
                "codex_queued",
                "untrusted-route",
            ] {
                db.conn.execute(
                    "UPDATE messages SET route=?,notice_at=1 WHERE id=?",
                    params![code, msg.id],
                )?;
                let old = lookup(p, &ops, &lead, &id)?.unwrap();
                let replay = send(p, &ops, &lead, &id, "different retry payload", now())?;
                assert_eq!(old.message_id, sent.message_id);
                assert_eq!(replay.message_id, old.message_id);
                assert_eq!(replay.route, status::code(code));
                assert_eq!(db.get(peer, &msg.id)?.route, code);
                assert_eq!(count(&db)?, 1);
            }
            let prior = team::operator_id(&db)?.unwrap();
            let next = Peer {
                host: Host::Operator,
                id: Uuid::new_v4(),
            };
            db.register(next, "present", "operator")?;
            db.conn.execute(
                "UPDATE hiai_team_runtime SET operator=? WHERE singleton=1",
                [next.to_string()],
            )?;
            assert!(lookup(p, &ops, &lead, &id).is_err());
            assert!(send(p, &ops, &lead, &id, "changed operator", now()).is_err());
            db.conn.execute(
                "UPDATE hiai_team_runtime SET operator=? WHERE singleton=1",
                [prior.to_string()],
            )?;
            db.conn.execute(
                "UPDATE hiai_message_kinds SET kind='info' WHERE message_id=?",
                [&msg.id],
            )?;
            assert!(lookup(p, &ops, &lead, &id).is_err());
            assert!(send(p, &ops, &lead, &id, "duplicate", now()).is_err());
            assert_eq!(count(&db)?, 1);
            Ok(())
        },
    )
}

#[test]
fn only_open_tickets_survive_retry_or_late_hook() -> Result<()> {
    isolated(
        "health::escalation_io::tests::only_open_tickets_survive_retry_or_late_hook",
        |p, work| {
            let (db, ops, peer) = project(p, &work.join("ops"), "lead")?;
            let lead = recipient(p, &ops)?;
            let id = Uuid::new_v4().to_string();
            state(p, &ops, &lead, &id, "pending")?;
            // No executable exists in the private runtime. A pre-spawn failure
            // is the sole reason to schedule recovery for this synthetic peer.
            db.register(peer, "idle", "hook")?;
            let sent = send(p, &ops, &lead, &id, "fixture alert", now())?;
            assert_eq!(sent.route, "retry_pending");
            let message = sent.message_id;
            assert!(retry_allowed(&db, peer, &message)?);
            state(p, &ops, &lead, &id, "escalated")?;
            assert!(retry_allowed(&db, peer, &message)?);
            assert_eq!(
                db.conn
                    .query_row("SELECT count(*) FROM hiai_push_recovery", [], |r| r
                        .get::<_, i64>(0))?,
                1
            );
            db.conn.execute(
                "UPDATE messages SET notice_at=1,route='hook_notice' WHERE id=?",
                [&message],
            )?;
            let packet = || crate::direct::hook_packet(&db, peer, std::slice::from_ref(&message));
            assert!(packet()?.contains("fixture alert"));
            assert!(crate::transport::escalations_current(
                &db,
                peer,
                std::slice::from_ref(&message)
            )?);
            state(p, &ops, &lead, &id, "closed")?;
            assert!(!crate::transport::escalations_current(
                &db,
                peer,
                std::slice::from_ref(&message)
            )?);
            assert!(!retry_allowed(&db, peer, &message)?);
            assert!(packet()?.is_empty());
            p.save_health(b"null", false)?;
            assert!(!retry_allowed(&db, peer, &message)?);
            assert!(packet()?.is_empty());
            state(p, &ops, &lead, &id, "pending")?;
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='ops'",
                [Uuid::new_v4().to_string()],
            )?;
            assert!(!retry_allowed(&db, peer, &message)?);
            assert!(packet()?.is_empty());
            assert!(db.get(peer, &message)?.read_ms.is_none());
            assert_eq!(count(&db)?, 1);
            Ok(())
        },
    )
}
