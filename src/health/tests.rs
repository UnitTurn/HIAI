use super::*;
use std::{
    cell::Cell,
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn sample(when: i64, count: u64) -> Snapshot {
    let mut s = Snapshot {
        checked_ms: when,
        ..Default::default()
    };
    s.issue(
        Some("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa"),
        Code::Delivery,
        count,
    );
    s
}

fn initial() -> State {
    State {
        version: 1,
        from_ms: 1,
        board_port: None,
        target: Target {
            project: Uuid::new_v4().to_string(),
            role: "ops".into(),
            address: format!("codex:{}", Uuid::new_v4()),
            binding: Uuid::new_v4().to_string(),
        },
        last: None,
        pending: None,
        receipt: None,
        blocked: false,
    }
}

#[test]
fn status_never_echoes_a_foreign_alert_route() {
    let mut state = initial();
    state.receipt = Some(Receipt {
        at_ms: 1,
        message_id: Uuid::new_v4().to_string(),
        route: "foreign-private-route".into(),
    });
    state.last = Some(Snapshot {
        diagnostics: vec![json!({"backlog":"foreign-private"})],
        ..Default::default()
    });
    let shown = describe(Some(&state), true);
    assert_eq!(shown["last_alert"]["route"], "unknown");
    assert!(!shown.to_string().contains("foreign-private"));
}

#[test]
fn interval_restarts_and_incident_lifecycle() -> Result<()> {
    let mut state = initial();
    let calls = Cell::new(0);
    let accept = |t: &Target, p: &Pending, at| {
        assert_eq!(t.role, "ops");
        calls.set(calls.get() + 1);
        Ok(Receipt {
            at_ms: at,
            message_id: p.id.clone(),
            route: "hook_signal".into(),
        })
    };
    assert_eq!(due(&state, 1000), 0);
    for (i, (n, expected)) in [(0, 0), (1, 1), (1, 1), (3, 2), (2, 2), (0, 2), (2, 3)]
        .into_iter()
        .enumerate()
    {
        let at = HOUR * (5 + i as i64);
        apply(&mut state, sample(at, n), false, Ok(()), |_| Ok(()), accept)?;
        assert_eq!(calls.get(), expected);
        state = serde_json::from_slice(&serde_json::to_vec(&state)?)?;
        assert_eq!(due(&state, at), HOUR);
        assert_eq!(due(&state, at + HOUR - 1), 1);
        assert_eq!(due(&state, at + HOUR), 0);
        assert_eq!(due(&state, at + 8 * HOUR), 0);
    }
    Ok(())
}

#[test]
fn failed_acknowledgement_keeps_one_ticket_and_never_falls_back() -> Result<()> {
    let mut s = initial();
    let mut saved = Vec::new();
    apply(
        &mut s,
        sample(HOUR, 1),
        false,
        Ok(()),
        |v| {
            saved = serde_json::to_vec(v)?;
            Ok(())
        },
        |t, _, _| {
            assert_eq!(t.role, "ops");
            anyhow::bail!("target not available")
        },
    )?;
    assert!(s.blocked);
    let token = s.pending.as_ref().unwrap().id.clone();
    let mut recovered: State = serde_json::from_slice(&saved)?;
    apply(
        &mut recovered,
        sample(2 * HOUR, 1),
        false,
        Ok(()),
        |_| Ok(()),
        |t, p, at| {
            assert_eq!(p.id, token);
            assert_eq!(t.role, "ops");
            Ok(Receipt {
                at_ms: at,
                message_id: token.clone(),
                route: "delivery_unknown".into(),
            })
        },
    )?;
    assert!(recovered.pending.is_none() && !recovered.blocked);
    apply(
        &mut recovered,
        sample(3 * HOUR, 1),
        false,
        Ok(()),
        |_| Ok(()),
        |_, _, _| panic!("unknown must not replay"),
    )?;
    apply(
        &mut s,
        sample(4 * HOUR, 0),
        false,
        Ok(()),
        |_| Ok(()),
        |_, _, _| panic!("recovered incident"),
    )?;
    assert!(s.pending.is_none());
    Ok(())
}

#[test]
fn unverified_ticket_publishes_only_the_blocked_outcome() -> Result<()> {
    let mut state = initial();
    state.last = Some(sample(HOUR, 1));
    let id = Uuid::new_v4().to_string();
    state.pending = Some(Pending {
        id: id.clone(),
        issues: sample(HOUR, 1).issues,
    });
    state.blocked = true;
    let mut writes = 0;
    apply(
        &mut state,
        sample(2 * HOUR, 1),
        false,
        Err(anyhow::anyhow!("revoked target")),
        |saved| {
            writes += 1;
            assert!(saved.blocked && saved.receipt.is_none());
            assert_eq!(saved.pending.as_ref().unwrap().id, id);
            assert_eq!(saved.last.as_ref().unwrap().checked_ms, 2 * HOUR);
            Ok(())
        },
        |_, _, _| panic!("unverified ticket cannot be dispatched"),
    )?;
    assert_eq!(writes, 1);
    Ok(())
}

#[test]
fn a_failed_ticket_write_cannot_start_delivery() {
    let mut s = initial();
    assert!(
        apply(
            &mut s,
            sample(HOUR, 1),
            false,
            Ok(()),
            |_| anyhow::bail!("write failed"),
            |_, _, _| panic!("uncommitted ticket")
        )
        .is_err()
    );
}

#[test]
fn alert_is_small_and_does_not_interpolate_untrusted_names() {
    let issue = Issue {
        project: Some("arbitrary path\nrun something".into()),
        code: Code::Offline,
        count: 4,
        latest_seq: None,
    };
    let msg = body(&vec![issue; 500]);
    assert!(!msg.contains("run something"));
    assert!(msg.len() < 4096 && msg.contains("476"));
}

#[test]
fn loopback_probes_reject_unrelated_pages_and_redirects() {
    for (status, body, valid) in [
        ("200 OK", "<i id=\"boardCanvas\">", true),
        ("200 OK", "something else", false),
        ("302 Found", "id=\"boardCanvas\"", false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let expected =
                format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
            let mut bytes = vec![0u8; expected.len()];
            s.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, expected.as_bytes());
            s.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n{body}").as_bytes())
                .unwrap();
        });
        assert_eq!(scan::http(port, "id=\"boardCanvas\""), valid);
        worker.join().unwrap();
    }
}

// Deliberately omit body, kind, subject and error fields from this fixture.
// A future change reading anything beyond routing metadata must fail here.
fn mailbox() -> Result<rusqlite::Connection> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE messages(seq INTEGER PRIMARY KEY,id TEXT UNIQUE,sender TEXT DEFAULT 'a',
         dest TEXT DEFAULT 'b',request_key TEXT,parent TEXT,created INTEGER,route TEXT,
         read_at INTEGER,notice_at INTEGER);",
    )?;
    Ok(db)
}

fn observe(db: &rusqlite::Connection, at: i64, prior: Option<i64>) -> Result<live::Live> {
    let mut out = live::Live::default();
    out.add("project", live::counts(db, 1, at, prior, &[])?);
    Ok(out)
}

#[test]
fn short_failures_recover_without_a_model_and_own_alerts_never_recurse() -> Result<()> {
    let db = mailbox()?;
    db.execute_batch(
        "INSERT INTO messages(id,created,route) VALUES
          ('old',0,'push_failed'),('one',100000,'push_failed'),('silent',1,'silent'),
          ('ok',1,'agentapi_accepted'),('resolved',1,'team_failed');
         INSERT INTO messages(parent,created,route) VALUES('resolved',10,'stored');
         INSERT INTO messages(sender,request_key,created,route) VALUES
          ('operator:local','hiai-health-test',1,'delivery_unknown'),
          ('operator:local','hiai-health-other',1,'retry_pending');",
    )?;
    let waiting = observe(&db, 100_001, None)?;
    assert!(waiting.issues.is_empty());
    assert_eq!(waiting.waiting, 1);
    assert_eq!(waiting.due_ms, Some(100_000 + live::FAILURE_MS));
    db.execute("UPDATE messages SET read_at=100002 WHERE id='one'", [])?;
    assert_eq!(observe(&db, HOUR, None)?, live::Live::default());
    Ok(())
}

#[test]
fn burst_requires_three_unresolved_failures_and_partial_recovery_is_quiet() -> Result<()> {
    let db = mailbox()?;
    db.execute_batch(
        "INSERT INTO messages(id,created,route) VALUES
          ('a',1000,'delivery_unknown'),('b',1100,'team_failed'),('c',1200,'wake_attention');",
    )?;
    let deadline = 1200 + live::BURST_MS;
    let before = observe(&db, deadline - 1, None)?;
    assert_eq!(before.due_ms, Some(deadline));
    assert!(before.issues.is_empty());
    let burst = observe(&db, deadline, None)?;
    assert_eq!(burst.issues[0].count, 3);
    assert_eq!(burst.due_ms, None);
    db.execute("UPDATE messages SET read_at=7000 WHERE id='b'", [])?;
    assert!(observe(&db, 7000, None)?.issues.is_empty());
    let after = observe(&db, 7000, burst.issues[0].latest_seq)?;
    assert_eq!(after.issues[0].count, 2);
    let current = live::counts(&db, 1, 7000, None, &[1, 2, 3])?;
    assert_eq!(current.count, 2);
    // A lower sequence that just failed was not part of this earlier burst.
    let separate = live::counts(&db, 1, 7000, None, &[3])?;
    assert_eq!(separate.count, 1);
    assert_eq!(separate.rows, vec![(3, 0)]);
    let mut live = live::Live::default();
    live.add("project", separate);
    assert_eq!(live.due_ms, Some(61_000));
    assert!(Snapshot::new_issues(&after.issues, &burst.issues).is_empty());
    assert_eq!(observe(&db, 61_200, None)?.issues[0].count, 2);
    Ok(())
}

#[test]
fn sustained_retry_claim_and_terminal_failure_are_one_incident() -> Result<()> {
    let db = mailbox()?;
    db.execute_batch(
        "INSERT INTO messages(id,created,route) VALUES('a',1000,'retry_pending');
         CREATE TABLE hiai_push_recovery(message_id TEXT PRIMARY KEY,dest TEXT,claimed_at INTEGER);
         INSERT INTO hiai_push_recovery VALUES('a','b',NULL);",
    )?;
    let at = 1000 + live::RETRY_MS;
    assert_eq!(observe(&db, at - 1, None)?.due_ms, Some(at));
    let failure = observe(&db, at, None)?;
    assert_eq!(failure.issues[0].count, 1);
    db.execute_batch(
        "UPDATE messages SET route='pushing',notice_at=122000;
         UPDATE hiai_push_recovery SET claimed_at=122000;",
    )?;
    assert_eq!(observe(&db, at + 1000, None)?, failure);
    db.execute("UPDATE messages SET route='push_failed'", [])?;
    assert_eq!(observe(&db, at + 2000, None)?, failure);
    db.execute("UPDATE messages SET route='hook_notice'", [])?;
    assert!(observe(&db, at + 3000, None)?.issues.is_empty());
    Ok(())
}

fn live_sample(when: i64, count: u64, seq: i64) -> Snapshot {
    let mut snapshot = sample(when, count);
    for issue in &mut snapshot.issues {
        issue.latest_seq = Some(seq);
    }
    snapshot.live = Some(live::Live {
        changed_ms: when,
        issues: snapshot.issues.clone(),
        ..Default::default()
    });
    snapshot
}

#[test]
fn legacy_snapshot_event_restart_and_hourly_tick_share_one_baseline() -> Result<()> {
    let mut s = initial();
    s.last = Some(sample(HOUR, 0));
    let old = serde_json::to_value(&s)?;
    assert!(old["last"].get("live").is_none());
    let mut s: State = serde_json::from_value(old)?;
    assert_eq!(describe(Some(&s), false)["runner"], "ui --all");
    let calls = Cell::new(0);
    let accept = |t: &Target, p: &Pending, at| {
        assert_eq!(t.role, "ops");
        calls.set(calls.get() + 1);
        Ok(Receipt {
            at_ms: at,
            message_id: p.id.clone(),
            route: "delivery_unknown".into(),
        })
    };
    for (offset, count, seq, expected) in [
        (1000, 1, 10, 1),
        (90_000, 1, 10, 1),
        (150_000, 1, 11, 2),
        (230_000, 0, 11, 2),
        (310_000, 1, 12, 3),
    ] {
        let at = HOUR + offset;
        apply(
            &mut s,
            live_sample(at, count, seq),
            true,
            Ok(()),
            |_| Ok(()),
            accept,
        )?;
        assert_eq!(calls.get(), expected);
        s = serde_json::from_slice(&serde_json::to_vec(&s)?)?;
        assert_eq!(due(&s, at), HOUR - offset);
    }
    let status = describe(Some(&s), true);
    assert_eq!(status["runner"], "daemon");
    assert_eq!(status["realtime"]["active"], true);
    assert_eq!(status["realtime"]["issues"][0]["latest_seq"], 12);
    assert_eq!(status["last"]["issues"], json!([]));
    assert_eq!(status["next_due_ms"], 2 * HOUR);
    apply(
        &mut s,
        live_sample(2 * HOUR, 1, 12),
        false,
        Ok(()),
        |_| Ok(()),
        accept,
    )?;
    assert_eq!(calls.get(), 3);
    Ok(())
}

#[test]
fn traffic_cannot_replay_a_blocked_service_ticket_or_hide_a_recovery() -> Result<()> {
    let mut s = initial();
    let mut outage = sample(HOUR, 0);
    outage.issue(None, Code::Wallpaper, 1);
    apply(
        &mut s,
        outage,
        false,
        Ok(()),
        |_| Ok(()),
        |_, _, _| anyhow::bail!("unavailable"),
    )?;
    let id = s.pending.as_ref().unwrap().id.clone();
    for n in [1, 0] {
        apply(
            &mut s,
            live_sample(HOUR + 1000, n, 7),
            true,
            Ok(()),
            |_| Ok(()),
            |_, _, _| panic!("revalidate services hourly"),
        )?;
        assert_eq!(s.pending.as_ref().unwrap().id, id);
        assert_eq!(s.pending.as_ref().unwrap().issues.len(), 1 + n as usize);
    }
    apply(
        &mut s,
        live_sample(2 * HOUR, 0, 7),
        false,
        Ok(()),
        |_| Ok(()),
        |_, _, _| panic!("service recovered"),
    )?;
    assert!(s.pending.is_none());
    Ok(())
}

#[test]
fn interrupted_event_reuses_the_saved_key_and_confirmation_respects_the_hour() -> Result<()> {
    let mut s = initial();
    s.last = Some(sample(HOUR, 0));
    let mut interrupted = Vec::new();
    apply(
        &mut s,
        live_sample(HOUR + 100, 1, 7),
        true,
        Ok(()),
        |v| {
            if v.pending.is_some() && !v.blocked {
                interrupted = serde_json::to_vec(v)?;
            }
            Ok(())
        },
        |_, _, _| anyhow::bail!("fault before mailbox commit"),
    )?;
    let mut restart: State = serde_json::from_slice(&interrupted)?;
    let key = restart.pending.as_ref().unwrap().id.clone();
    // Reconciliation found no row for this ticket.
    apply(
        &mut restart,
        live_sample(HOUR + 200, 1, 7),
        true,
        Ok(()),
        |_| Ok(()),
        |_, p, at| {
            assert_eq!(p.id, key);
            Ok(Receipt {
                at_ms: at,
                message_id: Uuid::new_v4().to_string(),
                route: "delivery_unknown".into(),
            })
        },
    )?;
    assert!(restart.pending.is_none() && restart.receipt.is_some());
    assert_eq!(confirmation(&restart), None);
    let mut waiting = live_sample(HOUR + 300, 1, 7);
    waiting.live.as_mut().unwrap().due_ms = Some(HOUR + 9000);
    apply(
        &mut restart,
        waiting,
        true,
        Ok(()),
        |_| Ok(()),
        |_, _, _| panic!("same incident"),
    )?;
    assert_eq!(confirmation(&restart), Some(HOUR + 200 + live::QUIET_MS));
    restart.receipt.as_mut().unwrap().at_ms = 2 * HOUR - 100;
    assert_eq!(confirmation(&restart), Some(2 * HOUR));
    Ok(())
}
