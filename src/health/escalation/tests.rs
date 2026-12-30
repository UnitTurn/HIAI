use super::*;
use crate::health::escalation_io::fixture;

#[test]
fn daemon_two_hours_are_idempotent_and_receipts_are_not_delivery_proof() -> Result<()> {
    fixture::isolated(
        "health::escalation::tests::daemon_two_hours_are_idempotent_and_receipts_are_not_delivery_proof",
        |profile, root| {
            let (mut db, ops, lead) = fixture::project(profile, &root.join("operations"), "lead")?;
            let watch = |db: &mut Store, p: Peer| -> Result<_> {
                let lease = crate::events::Lease::acquire(&db.root, p)?;
                ensure!(
                    db.arm_hook(p, Some("test"), &lease, 180, true)?,
                    "fixture did not acquire hook"
                );
                Ok(lease)
            };
            let _ops = watch(&mut db, ops.address.parse()?)?;
            let _lead = watch(&mut db, lead)?;
            let at = now();
            let mut s = State {
                version: 1,
                target: ops,
                from_ms: at - 3 * HOUR,
                last: None,
                pending: None,
                receipt: None,
                board_port: None,
                blocked: false,
            };
            let save = |s: &State| profile.save_health(&serde_json::to_vec(s)?, false);
            save(&s)?;
            let tick = runner::observe_daemon;
            let load = || read(profile)?.context("missing active settings");
            let count = |pattern: &str| -> Result<i64> {
                Ok(db.conn.query_row(
                    "SELECT count(*) FROM messages WHERE request_key GLOB ?",
                    [pattern],
                    |r| r.get(0),
                )?)
            };
            // The quiet baseline cannot create a ticket or infer a recipient.
            tick(at)?;
            assert_eq!(count("hiai-health-*")?, 0);
            assert_eq!(describe(Some(&load()?), true)["escalation"]["active"], 0);
            let id = Uuid::new_v4().to_string();
            db.conn.execute(
                "INSERT INTO messages(id,sender,dest,body,route,created,notice_at)
            VALUES(?1,?2,?3,'private','hook_signal',?4,?4)",
                params![
                    id,
                    team::operator_id(&db)?.unwrap().to_string(),
                    lead.to_string(),
                    at - 100
                ],
            )?;
            tick(at + HOUR)?;
            s = load()?;
            let first = describe(Some(&s), true);
            assert_eq!(first["escalation"]["max_rounds"], 1);
            assert_eq!(count("hiai-health-*")?, 1);
            assert_eq!(count("hiai-health-lead-*")?, 0);
            let before = profile.health_bytes()?;
            command(Some(Command::Check), None)?;
            command(Some(Command::Status), None)?;
            tick(at + HOUR + 5000)?;
            assert_eq!(before, profile.health_bytes()?);
            let held = profile.lock_health()?;
            tick(at + 2 * HOUR)?;
            assert_eq!(count("hiai-health-lead-*")?, 0);
            drop(held);
            tick(at + 2 * HOUR)?;
            assert_eq!(count("hiai-health-lead-*")?, 1);
            let mut committed = load()?;
            let record = &mut committed
                .last
                .as_mut()
                .unwrap()
                .escalation
                .as_mut()
                .unwrap()
                .incidents[0];
            assert_eq!(record.rounds, 2);
            assert_eq!(record.state, Stage::Escalated);
            let initial_id = record.id;
            let message = record.message.unwrap().to_string();
            assert_eq!(
                first["escalation"]["incidents"][0]["id"],
                initial_id.to_string()
            );
            assert!(crate::health::retry_allowed(&db, lead, &message)?);
            db.conn.execute(
                "UPDATE messages SET route='delivery_unknown' WHERE id=?",
                [&message],
            )?;
            // Simulate interruption after the mailbox commit but before saving the result.
            record.state = Stage::Pending;
            record.message = None;
            record.route = None;
            save(&committed)?;
            tick(at + 2 * HOUR + 6000)?;
            // Query the durable ledger before any status or workbench call.
            // Those read-only projections are allowed to refresh in memory.
            let disk = load()?.last.unwrap();
            let book = disk.escalation.unwrap();
            let replay = &book.incidents[0];
            assert_eq!(replay.state, Stage::Escalated);
            assert_eq!(replay.message, Some(Uuid::parse_str(&message)?));
            assert_eq!(replay.route.as_deref(), Some("delivery_unknown"));
            assert_eq!(replay.id, initial_id);
            assert_eq!(replay.rounds, 2);
            assert_eq!(disk.checked_ms, at + 2 * HOUR);
            assert_eq!(book.last_hour_ms, Some(disk.checked_ms));
            assert_eq!(count("hiai-health-lead-*")?, 1);
            let recovered = profile.health_bytes()?;
            tick(at + 2 * HOUR + 7000)?;
            let shown = command(Some(Command::Status), None)?;
            let updated = &shown["escalation"]["incidents"][0];
            assert_eq!(updated["route"], "delivery_unknown");
            assert_eq!(updated["message_id"], message);
            assert_eq!(updated["delivery_state"], "unknown");
            assert_eq!(updated["rounds"], 2);
            let ui = escalation_view(&db.root)?.unwrap();
            assert!(ui["incidents"][0].get("message_id").is_none());
            assert!(!ui.to_string().contains("private"));
            assert_eq!(profile.health_bytes()?, recovered);
            tick(at + 3 * HOUR)?;
            assert_eq!(count("hiai-health-*")?, 2);
            db.conn.execute(
                "UPDATE messages SET read_at=? WHERE id=?",
                params![at + 3 * HOUR, id],
            )?;
            tick(at + 4 * HOUR)?;
            let closed = command(Some(Command::Status), None)?;
            assert_eq!(closed["escalation"]["active"], 0);
            assert_eq!(closed["escalation"]["closed"], 1);
            assert!(!crate::health::retry_allowed(&db, lead, &message)?);
            assert_eq!(count("hiai-health-*")?, 2);
            command(Some(Command::Disable), None)?;
            tick(at + 5 * HOUR)?;
            assert!(read(profile)?.is_none());
            assert_eq!(count("hiai-health-*")?, 2);
            Ok(())
        },
    )
}

fn seat() -> Target {
    Target {
        project: Uuid::new_v4().to_string(),
        role: "lead".into(),
        address: format!("codex:{}", Uuid::new_v4()),
        binding: Uuid::new_v4().to_string(),
    }
}
fn sample(at: i64, code: Code, ids: &[(i64, u8)]) -> Snapshot {
    let mut scan = Snapshot {
        checked_ms: at,
        ..Default::default()
    };
    if !ids.is_empty() {
        scan.issues.push(Issue {
            project: Some("internal-project".into()),
            code,
            count: ids.len() as u64,
            latest_seq: ids.iter().map(|v| v.0).max(),
        });
        scan.evidence
            .insert(("internal-project".into(), code), ids.to_vec());
    }
    scan
}
fn observed(book: &mut Book, at: i64, code: Code, rows: &[(i64, u8)], activity: bool) {
    book.advance(&sample(at, code, rows), activity, &[], || Some(seat()));
}

#[test]
fn genuine_rounds_restart_interleaving_recovery_and_recurrence() -> Result<()> {
    let mut book = Book::default();
    let rows = [(11, 0)];
    let original = seat();
    book.advance(&sample(HOUR, Code::Backlog, &rows), false, &[], || {
        Some(original.clone())
    });
    let first = book.incidents[0].clone();
    assert_eq!(first.rounds, 1);
    assert_eq!(first.state, Stage::Watching);
    book = serde_json::from_slice(&serde_json::to_vec(&book)?)?;
    observed(&mut book, HOUR + 3, Code::Backlog, &[], true);
    observed(&mut book, HOUR + 8, Code::Backlog, &rows, false);
    assert_eq!(book.incidents[0], first);
    observed(&mut book, 2 * HOUR, Code::Backlog, &rows, false);
    let ticket = book.incidents[0].ticket.unwrap();
    assert!(book.allows(&ticket.to_string(), &original));
    assert_eq!(book.incidents[0].reason, Some(Reason::Persistent));
    assert_eq!(book.incidents[0].id, first.id);
    assert_eq!(book.incidents[0].rounds, 2);
    book.incidents[0].state = Stage::Escalated;
    book.incidents[0].route = Some("delivery_unknown".into());
    observed(&mut book, 3 * HOUR, Code::Backlog, &rows, false);
    assert!(!book.pending());
    assert_eq!(book.incidents[0].ticket, Some(ticket));
    observed(&mut book, 4 * HOUR, Code::Backlog, &[], false);
    assert_eq!(book.incidents[0].state, Stage::Closed);
    assert!(!book.allows(&ticket.to_string(), &original));
    observed(&mut book, 5 * HOUR, Code::Backlog, &rows, false);
    assert_ne!(book.incidents[0].id, first.id);
    assert_ne!(book.incidents[0].lead, first.lead);
    assert_eq!(book.incidents[0].rounds, 1);
    assert_eq!(view(Some(&book), false)["closed"], 1);
    Ok(())
}

#[test]
fn minimal_lead_pin_rechecks_the_full_identity_and_forgets_legacy_cleartext() -> Result<()> {
    let original = seat();
    let mut book = Book::default();
    book.advance(&sample(HOUR, Code::Delivery, &[(3, 1)]), true, &[], || {
        Some(original.clone())
    });
    let ticket = book.incidents[0].ticket.unwrap().to_string();
    let mut legacy = json!(book);
    legacy["incidents"][0]["lead"] = json!(original);
    let imported: Book = serde_json::from_value(legacy)?;
    assert_eq!(imported.incidents[0].lead, book.incidents[0].lead);
    let serialized = serde_json::to_string(&imported)?;
    for raw in [&original.address, &original.project, &original.binding] {
        assert!(!serialized.contains(raw));
    }
    let restored: Book = serde_json::from_str(&serialized)?;
    assert!(restored.allows(&ticket, &original));
    for field in ["project", "role", "address", "binding"] {
        let mut value = json!(original);
        value[field] = json!(Uuid::new_v4());
        assert!(!restored.allows(&ticket, &serde_json::from_value(value)?));
    }
    Ok(())
}

#[test]
fn missing_or_replaced_target_does_not_inherit_an_open_issue() {
    let mut book = Book::default();
    let rows = [(42, 0)];
    book.advance(&sample(HOUR, Code::Backlog, &rows), false, &[], || None);
    book.advance(&sample(2 * HOUR, Code::Backlog, &rows), false, &[], || {
        panic!("cannot resolve a new seat")
    });
    let i = &book.incidents[0];
    assert!(i.lead.is_none());
    assert_eq!(i.state, Stage::Blocked);
    assert!(i.ticket.is_none());
    assert!(!book.pending());
    let missing_id = i.id;
    observed(&mut book, 3 * HOUR, Code::Backlog, &rows, false);
    assert_eq!(book.incidents[0].id, missing_id);
    assert_eq!(book.incidents[0].rounds, 3);
    assert_eq!(book.incidents[0].state, Stage::Blocked);
    assert!(book.incidents[0].lead.is_none() && book.incidents[0].ticket.is_none());
    let mut bound = Book::default();
    let old = seat();
    bound.advance(&sample(HOUR, Code::Backlog, &rows), false, &[], || {
        Some(old.clone())
    });
    let mut changed = old.clone();
    changed.binding = Uuid::new_v4().to_string();
    bound.advance(&sample(2 * HOUR, Code::Backlog, &rows), false, &[], || {
        Some(changed.clone())
    });
    let ticket = bound.incidents[0].ticket.unwrap().to_string();
    assert!(bound.allows(&ticket, &old));
    assert!(!bound.allows(&ticket, &changed));
}

#[test]
fn quiet_restart_discards_only_orphaned_intents_without_adopting_a_later_lead() -> Result<()> {
    fixture::isolated(
        "health::escalation::tests::quiet_restart_discards_only_orphaned_intents_without_adopting_a_later_lead",
        |profile, root| {
            let (db, ops, _) = fixture::project(profile, &root.join("ops"), "lead")?;
            assert!(escalation_io::recipient(profile, &ops).is_ok());
            let at = now();
            let rows = [(7, 0)];
            let mut book = Book::default();
            book.advance(&sample(at - HOUR, Code::Backlog, &rows), false, &[], || {
                None
            });
            let mut second = sample(at, Code::Backlog, &rows);
            book.advance(&second, false, &[], || {
                panic!("no new target for this incident")
            });
            let event = book.incidents[0].id;
            second.live = Some(live::Live::default());
            let mut state = State {
                version: 1,
                target: ops,
                from_ms: at - 3 * HOUR,
                last: Some(second),
                pending: None,
                receipt: None,
                board_port: None,
                blocked: false,
            };
            // A saved a pending intent without a recipient. C could leave
            // the same ticket behind after marking it blocked.
            for stage in [Stage::Pending, Stage::Blocked] {
                let mut legacy = book.clone();
                legacy.incidents[0].state = stage;
                legacy.incidents[0].ticket = Some(Uuid::new_v4());
                state.last.as_mut().unwrap().escalation = Some(legacy);
                checkpoint(profile, &state)?;
                runner::observe_daemon(at + 5000)?;
                let saved = read(profile)?.unwrap().last.unwrap();
                assert_eq!(saved.checked_ms, at);
                let mut restored = saved.escalation.unwrap();
                let item = &restored.incidents[0];
                assert_eq!(item.state, Stage::Blocked);
                assert_eq!(item.rounds, 2);
                assert_eq!(item.id, event);
                assert!(item.lead.is_none() && item.ticket.is_none());
                assert!(item.message.is_none() && item.route.is_none());
                observed(&mut restored, at + HOUR, Code::Backlog, &rows, false);
                let next = &restored.incidents[0];
                assert_eq!(next.id, event);
                assert_eq!(next.rounds, 3);
                assert_eq!(next.state, Stage::Blocked);
                assert!(next.lead.is_none() && next.ticket.is_none());
            }
            let receipt = Uuid::new_v4();
            let item = &mut book.incidents[0];
            item.state = Stage::Pending;
            item.message = Some(receipt);
            item.route = Some("delivery_unknown".into());
            assert!(item.block_unpinned());
            assert_eq!(item.message, Some(receipt));
            assert_eq!(item.route.as_deref(), Some("delivery_unknown"));
            assert!(!item.block_unpinned());
            assert_eq!(
                db.conn
                    .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                0
            );
            Ok(())
        },
    )
}

#[test]
fn unchanged_activity_is_quiet_and_replacements_restart_rounds() {
    let mut book = Book::default();
    observed(&mut book, HOUR, Code::Delivery, &[(2, 0), (4, 0)], false);
    let old = book.clone();
    observed(&mut book, HOUR + 5, Code::Delivery, &[(2, 0), (4, 0)], true);
    assert_eq!(book, old);
    observed(
        &mut book,
        HOUR + 15,
        Code::Delivery,
        &[(4, 0), (5, 0)],
        true,
    );
    observed(
        &mut book,
        2 * HOUR,
        Code::Delivery,
        &[(5, 0), (6, 0)],
        false,
    );
    assert!(!book.pending());
    assert_eq!(book.incidents[0].rounds, 1);
    observed(&mut book, 3 * HOUR, Code::Delivery, &[(9, 0)], false);
    assert_ne!(old.incidents[0].id, book.incidents[0].id);
    assert_eq!(book.incidents[0].rounds, 1);
    observed(
        &mut book,
        3 * HOUR + 7,
        Code::Delivery,
        &[(9, 0), (10, 0)],
        true,
    );
    assert_eq!(book.incidents[0].reason, Some(Reason::Worsened));
    let earlier = book.incidents[0].ticket;
    book.incidents[0].state = Stage::Escalated;
    observed(
        &mut book,
        3 * HOUR + 15,
        Code::Delivery,
        &[(9, 0), (10, 2)],
        true,
    );
    assert_eq!(book.incidents[0].reason, Some(Reason::NewFailure));
    assert_ne!(earlier, book.incidents[0].ticket);
    assert!(text(&[&book.incidents[0]]).contains("待核对"));
}

#[test]
fn simultaneous_critical_and_failure_share_one_redacted_ticket() {
    let mut book = Book::default();
    let mut sample = sample(HOUR, Code::Delivery, &[(15, 1)]);
    sample.issue(Some("other-project"), Code::Blocker, 1);
    let lead = seat();
    book.advance(&sample, true, &[], || Some(lead.clone()));
    assert_eq!(book.incidents.len(), 2);
    assert_eq!(book.incidents[0].ticket, book.incidents[1].ticket);
    assert!(
        book.incidents
            .iter()
            .all(|i| i.rounds == 0 && i.state == Stage::Pending)
    );
    let note = text(&book.incidents.iter().collect::<Vec<_>>());
    let id = Uuid::new_v4();
    book.incidents[0].message = Some(id);
    book.incidents[0].route = Some("retry_pending".into());
    let web = view(Some(&book), false);
    let local = view(Some(&book), true);
    assert_eq!(local["incidents"][0]["message_id"], id.to_string());
    assert_eq!(web["incidents"][0]["delivery_state"], "pending");
    for forbidden in [
        "internal-project",
        "other-project",
        &lead.binding,
        &lead.address,
        &id.to_string(),
    ] {
        assert!(!note.contains(forbidden));
        assert!(!web.to_string().contains(forbidden));
    }
}

#[test]
fn unreadable_project_is_not_recovery_or_a_second_hour_of_evidence() {
    let mut book = Book::default();
    observed(&mut book, HOUR, Code::Backlog, &[(4, 0)], false);
    let mut missing = Snapshot {
        checked_ms: 2 * HOUR,
        ..Default::default()
    };
    missing.unobserved.push("internal-project".to_owned());
    book.advance(&missing, false, &[], || None);
    assert_eq!(book.incidents[0].state, Stage::Watching);
    observed(&mut book, 3 * HOUR, Code::Backlog, &[(4, 0)], false);
    assert_eq!(book.incidents[0].rounds, 1);
    assert!(!book.pending());
}

#[test]
fn unavailable_mailbox_is_itself_an_issue_and_new_blockers_need_fresh_evidence() {
    let mut book = Book::default();
    let mut scan = Snapshot {
        checked_ms: HOUR,
        ..Default::default()
    };
    scan.issue(Some("unreadable"), Code::Project, 1);
    scan.unobserved.push("unreadable".to_owned());
    book.advance(&scan, false, &[], || Some(seat()));
    scan.checked_ms += HOUR;
    book.advance(&scan, false, &[], || None);
    assert_eq!(book.incidents[0].reason, Some(Reason::Persistent));
    let mut alerts = Book::default();
    observed(&mut alerts, HOUR, Code::Blocker, &[(20, 0), (40, 0)], true);
    let earlier = alerts.incidents[0].ticket;
    alerts.incidents[0].state = Stage::Escalated;
    observed(
        &mut alerts,
        HOUR + 10,
        Code::Blocker,
        &[(20, 0), (40, 0)],
        true,
    );
    assert!(!alerts.pending());
    observed(
        &mut alerts,
        HOUR + 20,
        Code::Blocker,
        &[(20, 0), (50, 0)],
        true,
    );
    assert_ne!(alerts.incidents[0].ticket, earlier);
    assert_eq!(alerts.incidents[0].reason, Some(Reason::Critical));
}

#[test]
fn uncommitted_intent_needs_an_observation_and_rebinding_cannot_retarget_it() -> Result<()> {
    fixture::isolated(
        "health::escalation::tests::uncommitted_intent_needs_an_observation_and_rebinding_cannot_retarget_it",
        |profile, root| {
            let (db, ops, _) = fixture::project(profile, &root.join("ops"), "lead")?;
            let mut state = State {
                version: 1,
                target: ops,
                from_ms: 1,
                last: None,
                pending: None,
                receipt: None,
                board_port: None,
                blocked: false,
            };
            let count = || -> Result<i64> {
                Ok(db.conn.query_row(
                    "SELECT count(*) FROM messages WHERE request_key GLOB 'hiai-health-lead-*'",
                    [],
                    |r| r.get(0),
                )?)
            };
            let observe = |state: &mut State, at, ids: &[(i64, u8)], activity| -> Result<()> {
                let mut report = sample(at, Code::Backlog, ids);
                plan(profile, state, &mut report, activity);
                state.last = Some(report);
                profile.save_health(&serde_json::to_vec(state)?, false)
            };
            let ids = [(12, 0)];
            observe(&mut state, HOUR, &ids, false)?;
            observe(&mut state, 2 * HOUR, &ids, false)?;
            // Even a freshly planned ticket cannot create mail on restore.
            let before = profile.health_bytes()?;
            restore(profile, &mut state)?;
            assert_eq!(profile.health_bytes()?, before);
            assert_eq!(count()?, 0);
            let mut restart = read(profile)?.unwrap();
            restore(profile, &mut restart)?;
            observe(&mut restart, 2 * HOUR + 5000, &[], true)?;
            flush(profile, &mut restart)?;
            assert_eq!(count()?, 0);
            assert_eq!(
                describe(Some(&restart), true)["escalation"]["incidents"][0]["state"],
                "pending"
            );
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            observe(&mut restart, 3 * HOUR, &ids, false)?;
            flush(profile, &mut restart)?;
            assert_eq!(count()?, 0);
            assert_eq!(describe(Some(&restart), true)["escalation"]["blocked"], 1);
            observe(&mut restart, 4 * HOUR, &[], false)?;
            observe(&mut restart, 5 * HOUR, &[(47, 0)], false)?;
            observe(&mut restart, 6 * HOUR, &[(47, 0)], false)?;
            flush(profile, &mut restart)?;
            assert_eq!(count()?, 1);
            assert_eq!(describe(Some(&restart), true)["escalation"]["closed"], 1);
            Ok(())
        },
    )
}

#[cfg(windows)]
#[test]
fn missing_target_and_reader_contention_commit_only_the_final_outcome() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    fixture::isolated(
        "health::escalation::tests::missing_target_and_reader_contention_commit_only_the_final_outcome",
        |profile, root| {
            let (db, ops, _) = fixture::project(profile, &root.join("ops"), "lead-helper")?;
            let mut s = State {
                version: 1,
                target: ops,
                from_ms: 1,
                last: None,
                pending: None,
                receipt: None,
                board_port: None,
                blocked: false,
            };
            let _lock = profile.lock_health()?;
            let mut first = sample(HOUR, Code::Backlog, &[(3, 0)]);
            plan(profile, &s, &mut first, false);
            s.last = Some(first);
            checkpoint(profile, &s)?;
            let mut next = sample(HOUR * 2, Code::Backlog, &[(3, 0)]);
            plan(profile, &s, &mut next, false);
            s.last = Some(next);
            let reader = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(profile.user_files().join("health.json"))?;
            assert!(
                profile
                    .save_health(&serde_json::to_vec(&s)?, false)
                    .is_err()
            );
            let release = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(25));
                drop(reader);
            });
            checkpoint(profile, &s)?;
            release.join().unwrap();
            let saved = read(profile)?.unwrap();
            let book = saved.last.unwrap().escalation.unwrap();
            assert_eq!(book.incidents[0].state, Stage::Blocked);
            assert_eq!(book.incidents[0].rounds, 2);
            assert!(book.incidents[0].ticket.is_none());
            assert_eq!(
                db.conn
                    .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                0
            );
            Ok(())
        },
    )
}
