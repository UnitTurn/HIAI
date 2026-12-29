use super::scan::Code;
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
        apply(&mut state, sample(at, n), |_| Ok(()), accept)?;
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
        |_| Ok(()),
        |_, _, _| panic!("unknown must not replay"),
    )?;
    apply(
        &mut s,
        sample(4 * HOUR, 0),
        |_| Ok(()),
        |_, _, _| panic!("recovered incident"),
    )?;
    assert!(s.pending.is_none());
    Ok(())
}

#[test]
fn a_failed_ticket_write_cannot_start_delivery() {
    let mut s = initial();
    assert!(
        apply(
            &mut s,
            sample(HOUR, 1),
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
