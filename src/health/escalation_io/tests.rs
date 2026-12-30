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
fn shared_ticket_after_ops_commit_survives_local_contention() -> Result<()> {
    isolated(
        "health::escalation_io::tests::shared_ticket_after_ops_commit_survives_local_contention",
        |p, work| {
            let (db, ops, _) = project(p, &work.join("ops"), "lead")?;
            let (secondary, other, _) = project(p, &work.join("second"), "lead")?;
            let lead = recipient(p, &ops)?;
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
            for (round, n) in [(1, 16), (2, 27)] {
                let mut scan = Snapshot {
                    checked_ms: start + round * HOUR,
                    ..Default::default()
                };
                scan.issue(Some(&ops.project), Code::Backlog, n);
                scan.evidence.insert(
                    (ops.project.clone(), Code::Backlog),
                    (1..=n as i64).map(|i| (i, 0)).collect(),
                );
                scan.issue(Some(&ops.project), Code::Delivery, 1);
                scan.evidence
                    .insert((ops.project.clone(), Code::Delivery), vec![(42, 0)]);
                if round == 2 {
                    scan.issue(Some(&other.project), Code::Backlog, 1);
                    scan.evidence
                        .insert((other.project.clone(), Code::Backlog), vec![(1, 0)]);
                }
                escalation::plan(p, &runtime, &mut scan, false);
                runtime.last = Some(scan);
            }
            let last = runtime.last.as_ref().unwrap();
            let book = serde_json::to_value(&last.escalation)?;
            let events = book["incidents"].as_array().unwrap();
            assert_eq!(events.len(), 3);
            let pair = events
                .iter()
                .filter(|v| v["project"] == ops.project)
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            let id = pair[0]["ticket"].as_str().unwrap();
            assert!(pair.iter().all(|v| v["ticket"] == id && v["rounds"] == 2));
            for reason in ["worsened", "persistent"] {
                assert!(pair.iter().any(|v| v["reason"] == reason));
            }
            let pending = Pending {
                id: Uuid::new_v4().to_string(),
                issues: last.issues.clone(),
            };
            p.save_health(&serde_json::to_vec(&runtime)?, false)?;
            let ops_receipt = deliver(p, &ops, &pending, now())?;
            assert_eq!(count(&db)?, 1);
            let attempt = || send(p, &ops, &lead, id, "shared alert", now());
            let check_busy = || -> Result<()> {
                let err = attempt().unwrap_err();
                assert_eq!(cause(&err), "local_busy");
                assert!(lookup(p, &ops, &lead, id)?.is_none());
                assert_eq!(count(&db)?, 1);
                Ok(())
            };
            {
                let _held = crate::global::enrollment_lock(&db.root)?;
                check_busy()?;
            }
            {
                let _held = team::gate(&db.root, true)?;
                check_busy()?;
            }
            {
                let tx = rusqlite::Transaction::new_unchecked(
                    &db.conn,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                check_busy()?;
                tx.rollback()?;
            }
            let lock = crate::global::enrollment_lock(&db.root)?;
            let source = crate::global::enrollment_lock(&secondary.root)?;
            let sent = send_locked(
                p,
                &ops,
                &lead,
                id,
                "shared alert",
                now(),
                vec![lock, source],
            )?;
            let _other = crate::global::enrollment_lock(&secondary.root)?;
            assert_ne!(ops_receipt.message_id, sent.message_id);
            assert_eq!(sent.route, "hook_pending");
            // A lock acquired after the insertion cannot obscure a receipt.
            let _held = crate::global::enrollment_lock(&db.root)?;
            assert_eq!(attempt()?.message_id, sent.message_id);
            let mut restart = read(p)?.unwrap();
            escalation::restore(p, &mut restart)?;
            let after = serde_json::to_value(&restart.last.unwrap().escalation)?;
            let recorded = after["incidents"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["ticket"] == id)
                .collect::<Vec<_>>();
            assert_eq!(recorded.len(), 2);
            assert!(
                recorded
                    .iter()
                    .all(|v| v["message"] == sent.message_id && v["rounds"] == 2)
            );
            assert_eq!(count(&db)?, 2);
            assert_eq!(count(&secondary)?, 0);
            Ok(())
        },
    )
}

#[test]
fn diagnosis_uses_typed_causes_and_commit_boundary() -> Result<()> {
    let busy = || anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    let private = "private path: local_busy target_invalid";
    let unrelated = Reason::Unavailable.wrap(anyhow::anyhow!(private));
    assert_eq!(cause(&unrelated), "local_unavailable");
    assert_eq!(format!("{unrelated:#}"), "local_unavailable");
    assert_eq!(format!("{unrelated:?}"), "local_unavailable");
    let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, private);
    assert_eq!(
        cause(&Reason::Invalid.wrap(denied.into())),
        "local_unavailable"
    );
    let failure = |result, prior| reconcile(result, prior, 1).unwrap_err();
    assert_eq!(cause(&failure(Err(busy()), Ok(None))), "local_busy");
    let locked = Reason::Invalid.wrap(busy().context(private));
    let deferred = failure::recheck::<()>(Err(locked)).unwrap_err();
    assert!(crate::recovery::contended(&deferred));
    assert!(!format!("{deferred:#}").contains(private));
    assert_eq!(
        cause(
            &Reason::Busy
                .wrap(busy())
                .context(mailbox::EscalationCommitted)
        ),
        "outcome_unknown"
    );
    assert_eq!(cause(&failure(Err(busy()), Err(busy()))), "outcome_unknown");
    assert_eq!(
        cause(&failure(
            Err(busy().context(mailbox::EscalationCommitted)),
            Ok(None)
        )),
        "outcome_unknown"
    );
    assert_eq!(cause(&failure(Ok(json!({})), Ok(None))), "outcome_unknown");
    let row = Receipt {
        at_ms: 1,
        message_id: Uuid::new_v4().to_string(),
        route: "delivery_unknown".into(),
    };
    assert_eq!(
        cause(&failure(Ok(json!({"id":"other"})), Ok(Some(row.clone())))),
        "ticket_conflict"
    );
    let prior = reconcile(
        Err(busy().context(mailbox::EscalationCommitted)),
        Ok(Some(row.clone())),
        2,
    )?;
    assert_eq!(prior.message_id, row.message_id);
    assert_eq!(prior.route, "delivery_unknown");
    Ok(())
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
            let missing =
                send_locked(p, &ops, &lead, &id, "empty locks", now(), vec![]).unwrap_err();
            assert_eq!(cause(&missing), "local_unavailable");
            let lock = crate::global::enrollment_lock(&db.root)?;
            assert!(send(p, &ops, &lead, &id, "blocked", now()).is_err());
            assert_eq!(count(&db)?, 0);
            drop(lock);
            assert!(send(p, &other_ops, &lead, &id, "foreign", now()).is_err());
            let other_lead = recipient(p, &other_ops)?;
            assert!(send(p, &ops, &other_lead, &id, "foreign", now()).is_err());
            assert!(send(p, &other_ops, &other_lead, &id, "foreign", now()).is_err());
            for bad in ["invalid", "00000000-0000-0000-0000-000000000000"] {
                assert_eq!(
                    cause(&send(p, &ops, &lead, bad, "bad", now()).unwrap_err()),
                    "ticket_conflict"
                );
            }
            db.conn.execute(
                "UPDATE peers SET source='cli' WHERE address=?",
                [&lead.address],
            )?;
            assert_eq!(cause(&recipient(p, &ops).unwrap_err()), "target_invalid");
            db.register(peer, "active", "hook")?;
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            assert_eq!(
                cause(&lookup(p, &ops, &lead, &id).unwrap_err()),
                "target_invalid"
            );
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
fn unreadable_grant_defers_retry_but_revocation_stops_it() -> Result<()> {
    isolated(
        "health::escalation_io::tests::unreadable_grant_defers_retry_but_revocation_stops_it",
        |p, work| {
            let (db, ops, peer) = project(p, &work.join("ops"), "lead")?;
            let lead = recipient(p, &ops)?;
            let id = Uuid::new_v4().to_string();
            state(p, &ops, &lead, &id, "pending")?;
            db.register(peer, "idle", "hook")?;
            let sent = send(p, &ops, &lead, &id, "fixture", now())?;
            assert_eq!(sent.route, "retry_pending");
            let grant = p.grants().join(format!("{}.json", ops.project));
            let original = std::fs::read(&grant)?;
            std::fs::write(&grant, b"invalid fixture")?;
            let retry = || retry_allowed(&db, peer, &sent.message_id);
            assert_eq!(cause(&retry().unwrap_err()), "local_unavailable");
            assert_eq!(
                cause(&lookup(p, &ops, &lead, &id).unwrap_err()),
                "local_unavailable"
            );
            assert_eq!(
                cause(&send(p, &ops, &lead, &id, "repeat", now()).unwrap_err()),
                "local_unavailable"
            );
            std::fs::write(&grant, original)?;
            assert!(retry()?);
            assert_eq!(
                lookup(p, &ops, &lead, &id)?.unwrap().message_id,
                sent.message_id
            );
            p.remove_registration(Uuid::parse_str(&ops.project)?, &db.root)?;
            assert!(!retry()?);
            assert_eq!(cause(&recipient(p, &ops).unwrap_err()), "target_invalid");
            assert_eq!(
                cause(&send(p, &ops, &lead, &id, "revoked", now()).unwrap_err()),
                "target_invalid"
            );
            assert_eq!(count(&db)?, 1);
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
                if matches!(code, "delivery_unknown" | "untrusted-route") {
                    assert!(!retry_allowed(&db, peer, &msg.id)?);
                }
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
            assert_eq!(
                cause(&send(p, &ops, &lead, &id, "changed operator", now()).unwrap_err()),
                "ticket_conflict"
            );
            db.conn.execute(
                "UPDATE hiai_team_runtime SET operator=? WHERE singleton=1",
                [prior.to_string()],
            )?;
            db.conn.execute(
                "UPDATE hiai_message_kinds SET kind='info' WHERE message_id=?",
                [&msg.id],
            )?;
            assert!(lookup(p, &ops, &lead, &id).is_err());
            assert_eq!(
                cause(&send(p, &ops, &lead, &id, "duplicate", now()).unwrap_err()),
                "ticket_conflict"
            );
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
