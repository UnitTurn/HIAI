use super::*;
use crate::{global::enrollment_lock, health::escalation_io::fixture};

fn load(p: &Profile) -> Result<State> {
    read(p)?.context("missing synthetic state")
}
fn ledger(s: &State) -> &Book {
    s.last.as_ref().unwrap().escalation.as_ref().unwrap()
}
fn notices(db: &Store) -> Result<i64> {
    Ok(db.conn.query_row(
        "SELECT count(*) FROM messages WHERE request_key GLOB 'hiai-health-lead-*'",
        [],
        |r| r.get(0),
    )?)
}
fn insert(db: &Store, peer: Peer, at: i64, route: &str) -> Result<()> {
    db.conn.execute(
        "INSERT INTO messages(id,sender,dest,body,route,created,notice_at)
        VALUES(?1,?2,?3,'do-not-export',?4,?5,?5)",
        params![
            Uuid::new_v4().to_string(),
            team::operator_id(db)?.unwrap().to_string(),
            peer.to_string(),
            route,
            at - 2 * HOUR - 1000
        ],
    )?;
    Ok(())
}

fn replay(name: &str, case: impl FnOnce(&Profile, &Store, i64, Uuid) -> Result<()>) -> Result<()> {
    fixture::isolated(name, |p, root| {
        let (mut db, ops, lead) = fixture::project(p, &root.join("operations"), "lead")?;
        let (other, _, foreign) = fixture::project(p, &root.join("foreign"), "lead")?;
        let mut leases = vec![];
        for who in [ops.address.parse()?, lead] {
            let lease = crate::events::Lease::acquire(&db.root, who)?;
            ensure!(
                db.arm_hook(who, Some("test"), &lease, 180, true)?,
                "missing test hook"
            );
            leases.push(lease);
        }
        let at = now();
        for _ in 0..16 {
            insert(&db, lead, at, "hook_signal")?;
        }
        insert(&db, lead, at, "stored_offline")?;
        let state = State {
            version: 1,
            target: ops,
            from_ms: at - 4 * HOUR,
            last: None,
            pending: None,
            receipt: None,
            board_port: None,
            blocked: false,
        };
        checkpoint(p, &state)?;
        runner::observe_daemon(at - HOUR)?;
        for _ in 0..11 {
            insert(&db, lead, at, "hook_signal")?;
        }
        insert(&other, foreign, at, "hook_signal")?;
        let lock = enrollment_lock(&db.root)?;
        runner::observe_daemon(at)?;
        let second = load(p)?;
        let items = ledger(&second)
            .incidents
            .iter()
            .filter(|i| i.project.as_ref() == Some(&second.target.project))
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .any(|i| i.count == 27 && i.reason == Some(Reason::Worsened))
        );
        assert!(
            items
                .iter()
                .any(|i| i.count == 1 && i.reason == Some(Reason::Persistent))
        );
        let ticket = items[0].ticket.unwrap();
        for item in &items {
            assert_eq!(item.rounds, 2);
            assert_eq!(item.ticket, Some(ticket));
            assert_eq!(item.state, Stage::Blocked);
            assert_eq!(item.blocked_reason, Some(Block::LocalBusy));
            assert_eq!(item.retry_count, 0);
            assert!(item.retry_at_ms.is_some());
        }
        assert_eq!(notices(&db)?, 0);
        assert_eq!(
            db.conn.query_row(
                "SELECT count(*) FROM messages WHERE request_key GLOB 'hiai-health-*'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        drop(lock);
        case(p, &db, at, ticket)?;
        assert_eq!(notices(&other)?, 0);
        Ok(())
    })
}

fn old_format(p: &Profile) -> Result<()> {
    let mut s = json!(load(p)?);
    for item in s["last"]["escalation"]["incidents"].as_array_mut().unwrap() {
        for key in [
            "blocked_reason",
            "retry_at_ms",
            "retry_count",
            "lookup_only",
        ] {
            item.as_object_mut().unwrap().remove(key);
        }
    }
    p.save_health(&serde_json::to_vec(&s)?, false)
}

#[test]
fn legacy_pair_commits_once_and_unknown_is_only_reconciled() -> Result<()> {
    replay(
        "health::escalation::resume_tests::legacy_pair_commits_once_and_unknown_is_only_reconciled",
        |p, db, at, ticket| {
            old_format(p)?;
            let raw = p.health_bytes()?.unwrap();
            let old = load(p)?;
            let original_ids = ledger(&old)
                .incidents
                .iter()
                .map(|i| i.id)
                .collect::<BTreeSet<_>>();
            runner::observe_daemon(at + 500)?;
            let resumed = load(p)?;
            assert_eq!(resumed.last.as_ref().unwrap().checked_ms, at);
            assert_eq!(ledger(&resumed).last_hour_ms, Some(at));
            assert_eq!(
                original_ids,
                ledger(&resumed).incidents.iter().map(|i| i.id).collect()
            );
            let (id,key,body):(String,String,String)=db.conn.query_row("SELECT id,request_key,body FROM messages WHERE request_key GLOB 'hiai-health-lead-*'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            assert_eq!(key, format!("hiai-health-lead-{ticket}"));
            for i in ledger(&resumed)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
            {
                assert_eq!(i.rounds, 2);
                assert_eq!(i.state, Stage::Escalated);
                assert_eq!(i.message, Some(Uuid::parse_str(&id)?));
                assert!(body.contains(&i.id.simple().to_string()[..12]));
            }
            assert!(!body.contains("do-not-export"));
            db.conn.execute(
                "UPDATE messages SET route='delivery_unknown' WHERE id=?",
                [&id],
            )?;
            p.save_health(&raw, false)?;
            runner::observe_daemon(at + 1000)?;
            let recovered = load(p)?;
            assert_eq!(notices(db)?, 1);
            for i in ledger(&recovered)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
            {
                assert_eq!(i.route.as_deref(), Some("delivery_unknown"));
                assert_eq!(i.message, Some(Uuid::parse_str(&id)?));
            }
            runner::observe_daemon(at + HOUR)?;
            // The other project has now reached its own second hour. Its
            // first escalation must not be mistaken for an original replay.
            let third = load(p)?;
            let another = ledger(&third)
                .incidents
                .iter()
                .find(|i| i.project != Some(third.target.project.clone()))
                .unwrap();
            assert_eq!(another.rounds, 2);
            assert_eq!(another.state, Stage::Escalated);
            assert_ne!(another.ticket, Some(ticket));
            assert_ne!(another.message, Some(Uuid::parse_str(&id)?));
            assert_eq!(notices(db)?, 2);
            assert_eq!(db.conn.query_row("SELECT count(*) FROM messages WHERE request_key=? AND id=? AND route='delivery_unknown'",params![key,id],|r|r.get::<_,i64>(0))?,1);
            assert_eq!(
                ledger(&third)
                    .incidents
                    .iter()
                    .filter(|i| i.ticket == Some(ticket)
                        && i.rounds == 3
                        && i.route.as_deref() == Some("delivery_unknown"))
                    .count(),
                2
            );
            Ok(())
        },
    )
}

#[test]
fn one_closed_source_leaves_only_the_live_witness_in_the_same_ticket() -> Result<()> {
    replay(
        "health::escalation::resume_tests::one_closed_source_leaves_only_the_live_witness_in_the_same_ticket",
        |p, db, at, ticket| {
            old_format(p)?;
            db.conn.execute(
                "UPDATE messages SET read_at=? WHERE route='stored_offline'",
                [at],
            )?;
            runner::observe_daemon(at + 300)?;
            let resumed = load(p)?;
            let body: String = db.conn.query_row(
                "SELECT body FROM messages WHERE request_key=?",
                [format!("hiai-health-lead-{ticket}")],
                |r| r.get(0),
            )?;
            let pair = ledger(&resumed)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            for i in pair {
                let remaining = i.code == Code::Backlog;
                assert_eq!(body.contains(&i.id.simple().to_string()[..12]), remaining);
                assert_eq!(
                    i.state,
                    if remaining {
                        Stage::Escalated
                    } else {
                        Stage::Closed
                    }
                );
                assert_eq!(i.rounds, 2);
            }
            assert_eq!(notices(db)?, 1);
            Ok(())
        },
    )
}

#[test]
fn long_contention_has_a_durable_bounded_budget_and_no_early_retry() -> Result<()> {
    replay(
        "health::escalation::resume_tests::long_contention_has_a_durable_bounded_budget_and_no_early_retry",
        |p, db, at, ticket| {
            let lock = enrollment_lock(&db.root)?;
            for attempt in 1..=5 {
                let first = load(p)?;
                let due = deadline(&first).unwrap();
                runner::observe_daemon(due - 1)?;
                assert_eq!(deadline(&load(p)?), Some(due));
                runner::observe_daemon(due)?;
                let held = load(p)?;
                assert_eq!(ledger(&held).last_hour_ms, Some(at));
                for i in ledger(&held)
                    .incidents
                    .iter()
                    .filter(|i| i.ticket == Some(ticket))
                {
                    assert_eq!(i.retry_count, attempt);
                    assert_eq!(i.blocked_reason, Some(Block::LocalBusy));
                }
            }
            drop(lock);
            assert_eq!(deadline(&load(p)?), None);
            runner::observe_daemon(at + 500_000)?;
            assert_eq!(notices(db)?, 0);
            runner::observe_daemon(at + HOUR)?;
            let hour = load(p)?;
            let pair = ledger(&hour)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            assert!(
                pair.iter()
                    .all(|i| i.state == Stage::Escalated && i.retry_count == 5 && i.rounds == 3)
            );
            assert_eq!(pair[0].message, pair[1].message);
            assert_eq!(deadline(&hour), None);
            Ok(())
        },
    )
}

#[test]
fn due_pair_retries_on_its_deadline_with_no_traffic_or_hourly_drift() -> Result<()> {
    replay(
        "health::escalation::resume_tests::due_pair_retries_on_its_deadline_with_no_traffic_or_hourly_drift",
        |p, db, at, ticket| {
            let due = deadline(&load(p)?).unwrap();
            runner::observe_daemon(due - 1)?;
            assert_eq!(notices(db)?, 0);
            runner::observe_daemon(due)?;
            let state = load(p)?;
            let pair = ledger(&state)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            assert!(pair.iter().all(|i| i.retry_count == 1
                && i.retry_at_ms.is_none()
                && i.state == Stage::Escalated
                && i.rounds == 2));
            assert_eq!(pair[0].message, pair[1].message);
            assert_eq!(ledger(&state).last_hour_ms, Some(at));
            assert_eq!(state.last.as_ref().unwrap().checked_ms, at);
            assert_eq!(notices(db)?, 1);
            Ok(())
        },
    )
}

#[test]
fn pending_without_original_and_conflicting_history_never_trigger_a_send() -> Result<()> {
    replay(
        "health::escalation::resume_tests::pending_without_original_and_conflicting_history_never_trigger_a_send",
        |p, db, at, ticket| {
            old_format(p)?;
            let original = load(p)?;
            for pending in [true, false] {
                let mut variant = load(p)?;
                variant.last = original.last.clone();
                let book = variant.last.as_mut().unwrap().escalation.as_mut().unwrap();
                for item in book
                    .incidents
                    .iter_mut()
                    .filter(|i| i.ticket == Some(ticket))
                {
                    if pending {
                        item.state = Stage::Pending;
                    } else if item.code == Code::Delivery {
                        item.route = Some("delivery_unknown".into());
                    }
                }
                checkpoint(p, &variant)?;
                runner::observe_daemon(at + 3000)?;
                let after = load(p)?;
                assert_eq!(notices(db)?, 0);
                assert_eq!(ledger(&after).last_hour_ms, Some(at));
                if !pending {
                    assert!(
                        ledger(&after)
                            .incidents
                            .iter()
                            .filter(|i| i.ticket == Some(ticket))
                            .all(|i| i.lookup_only
                                && i.blocked_reason == Some(Block::OutcomeUnknown))
                    );
                }
            }
            Ok(())
        },
    )
}

#[test]
fn timed_recheck_rejects_a_replaced_generation() -> Result<()> {
    replay(
        "health::escalation::resume_tests::timed_recheck_rejects_a_replaced_generation",
        |p, db, _, ticket| {
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            runner::observe_daemon(deadline(&load(p)?).unwrap())?;
            let rejected = load(p)?;
            for i in ledger(&rejected)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
            {
                assert_eq!(i.blocked_reason, Some(Block::TargetInvalid));
                assert!(i.retry_at_ms.is_none());
            }
            assert_eq!(notices(db)?, 0);
            Ok(())
        },
    )
}

fn ops_count(db: &Store) -> Result<i64> {
    Ok(db.conn.query_row("SELECT count(*) FROM messages WHERE request_key GLOB 'hiai-health-*' AND request_key NOT GLOB 'hiai-health-lead-*'",[],|r|r.get(0))?)
}

#[test]
fn withdrawn_grant_blocks_both_events_across_activity_and_hour() -> Result<()> {
    replay(
        "health::escalation::resume_tests::withdrawn_grant_blocks_both_events_across_activity_and_hour",
        |p, db, at, ticket| {
            old_format(p)?;
            let before = load(p)?;
            let ids = ledger(&before)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .map(|i| i.id)
                .collect::<BTreeSet<_>>();
            assert_eq!(ids.len(), 2);
            assert_eq!(p.detach(&db.root)?["revoked"], true);
            for check in [at + 1_000, at + HOUR] {
                runner::observe_daemon(check)?;
                let saved = load(p)?;
                let original = ledger(&saved)
                    .incidents
                    .iter()
                    .filter(|i| ids.contains(&i.id))
                    .collect::<Vec<_>>();
                assert_eq!(original.len(), 2);
                for item in original {
                    assert_eq!(item.ticket, Some(ticket));
                    assert_eq!(item.state, Stage::Blocked, "{:?}", item.code);
                    assert_eq!(item.blocked_reason, Some(Block::TargetInvalid));
                    assert_eq!(item.rounds, 2);
                    assert!(item.closed_ms.is_none() && item.retry_at_ms.is_none());
                }
                assert_eq!(notices(db)?, 0);
                assert_eq!(ops_count(db)?, 2);
            }
            Ok(())
        },
    )
}

#[test]
fn unreadable_grant_preserves_live_sequence_without_realerting_ops() -> Result<()> {
    replay(
        "health::escalation::resume_tests::unreadable_grant_preserves_live_sequence_without_realerting_ops",
        |p, db, at, ticket| {
            old_format(p)?;
            let before = load(p)?;
            let source = |s: &State| {
                s.last
                    .as_ref()
                    .unwrap()
                    .deliveries()
                    .iter()
                    .filter(|i| {
                        i.project.as_ref() == Some(&s.target.project) && i.code == Code::Delivery
                    })
                    .map(|i| (i.count, i.latest_seq))
                    .collect::<Vec<_>>()
            };
            let original = source(&before);
            assert_eq!(original.len(), 1);
            let grant = p.grants().join(format!("{}.json", before.target.project));
            let saved = std::fs::read(&grant)?;
            std::fs::write(&grant, b"temporarily unreadable")?;
            runner::observe_daemon(at + 1000)?;
            let missed = load(p)?;
            assert_eq!(source(&missed), original);
            assert_eq!(notices(db)?, 0);
            assert_eq!(ops_count(db)?, 2);
            assert!(
                ledger(&missed)
                    .incidents
                    .iter()
                    .filter(|i| i.ticket == Some(ticket))
                    .all(|i| i.blocked_reason == Some(Block::LocalUnavailable))
            );
            std::fs::write(&grant, saved)?;
            runner::observe_daemon(deadline(&missed).unwrap())?;
            let resumed = load(p)?;
            assert_eq!(source(&resumed), original);
            assert_eq!(resumed.last.as_ref().unwrap().checked_ms, at);
            let pair = ledger(&resumed)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            assert!(
                pair.iter()
                    .all(|i| i.state == Stage::Escalated && i.rounds == 2)
            );
            assert_eq!(pair[0].message, pair[1].message);
            assert_eq!(notices(db)?, 1);
            assert_eq!(ops_count(db)?, 2);
            Ok(())
        },
    )
}

#[test]
fn shared_receipt_is_read_only_and_bound_to_the_original_identity_and_id() -> Result<()> {
    replay(
        "health::escalation::resume_tests::shared_receipt_is_read_only_and_bound_to_the_original_identity_and_id",
        |p, db, at, ticket| {
            old_format(p)?;
            runner::observe_daemon(at + 500)?;
            let saved = load(p)?;
            let lead = escalation_io::recipient(p, &saved.target)?;
            let actor: Peer = lead.address.parse()?;
            let pair = ledger(&saved)
                .incidents
                .iter()
                .filter(|i| i.ticket == Some(ticket))
                .collect::<Vec<_>>();
            assert_eq!(pair.len(), 2);
            let id = pair[0].message.unwrap();
            assert_eq!(pair[1].message, Some(id));
            let ids = pair
                .iter()
                .map(|i| i.id.to_string())
                .collect::<BTreeSet<_>>();
            let key = id.to_string();
            db.conn.execute(
                "UPDATE messages SET route='hook_signal',notice_at=created WHERE id=?",
                [&key],
            )?;
            let baseline = p.health_bytes()?;
            let meta = || -> Result<(String, Option<i64>, i64)> {
                Ok(db.conn.query_row(
                    "SELECT route,read_at,(SELECT count(*) FROM messages) FROM messages WHERE id=?",
                    [&key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            };
            let check = |expected: &str, route: &str| -> Result<()> {
                let before = meta()?;
                let cli = command(Some(Command::Status), None)?;
                let web = escalation_view(&db.root)?.context("missing authorized view")?;
                for (source, local) in [(&cli["escalation"], true), (&web, false)] {
                    let visible = source["incidents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|row| row["id"].as_str().is_some_and(|v| ids.contains(v)))
                        .collect::<Vec<_>>();
                    assert_eq!(visible.len(), 2);
                    for row in visible {
                        assert_eq!(row["receipt_state"], expected);
                        assert_eq!(row["state"], "escalated");
                        assert_eq!(row["rounds"], 2);
                        assert_eq!(row["route"], route);
                        assert_eq!(row["delivery_state"], status::get(route).phase.as_str());
                        if local {
                            assert_eq!(row["message_id"], key);
                        } else {
                            assert!(row.get("message_id").is_none());
                        }
                    }
                }
                for private in [
                    &key,
                    &lead.address,
                    &lead.binding,
                    &lead.project,
                    &ticket.to_string(),
                    "do-not-export",
                    "private-answer",
                ] {
                    assert!(!web.to_string().contains(private));
                }
                assert_eq!(meta()?, before);
                assert_eq!(p.health_bytes()?, baseline);
                Ok(())
            };
            check("unread", "hook_signal")?;
            assert_eq!(meta()?.1, None);
            let ack = mailbox::acknowledge(
                &db.root,
                (
                    Some(actor),
                    lead.project.clone(),
                    Some(lead.binding.clone()),
                ),
                id,
            )?;
            assert_eq!(ack["duplicate"], false);
            assert_eq!(meta()?.1, ack["read_ms"].as_i64());
            check("read", "hook_signal")?;
            let mut db_for_reply = Store::open_registered(&db.root)?;
            mailbox::send(
                &mut db_for_reply,
                actor,
                team::operator_id(db)?.unwrap(),
                Text {
                    text: "private-answer".into(),
                    no_push: true,
                    ..Default::default()
                },
                Some(key.clone()),
                0,
                None,
            )?;
            check("replied", "hook_signal")?;
            db.conn.execute(
                "UPDATE messages SET route='delivery_unknown' WHERE id=?",
                [&key],
            )?;
            check("replied", "delivery_unknown")?;
            let mut mismatched = load(p)?;
            let row = &mut mismatched
                .last
                .as_mut()
                .unwrap()
                .escalation
                .as_mut()
                .unwrap()
                .incidents;
            let item = row.iter_mut().find(|i| i.ticket == Some(ticket)).unwrap();
            item.message = Some(Uuid::new_v4());
            let wrong = item.id;
            refresh(p, &mut mismatched);
            assert_eq!(
                ledger(&mismatched)
                    .incidents
                    .iter()
                    .find(|i| i.id == wrong)
                    .unwrap()
                    .receipt_state,
                escalation_io::ReceiptState::Unknown
            );
            assert!(!serde_json::to_string(&mismatched)?.contains("receipt_state"));
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            let status = command(Some(Command::Status), None)?;
            assert!(
                status["escalation"]["incidents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v["receipt_state"] == "unknown")
            );
            p.detach(&db.root)?;
            assert!(escalation_view(&db.root)?.is_none());
            assert_eq!(notices(db)?, 1);
            assert_eq!(p.health_bytes()?, baseline);
            Ok(())
        },
    )
}
