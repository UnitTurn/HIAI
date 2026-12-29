//! Synthetic, isolated metering tests.
use super::*;
use ledger::{Loaded, Row};
use prices::Rates;

fn fixture(host: Host) -> Member {
    Member {
        role: host.as_str().into(),
        title: "fixture".into(),
        peer: Peer {
            host,
            id: Uuid::new_v4(),
        },
        token: Uuid::new_v4().to_string(),
        bound: 1_700_000_000_000,
        after_seq: 0,
        registered: true,
    }
}
fn row(model: &str, input: u64, cached: Option<u64>, output: u64) -> Row {
    Row {
        at: 1_700_000_123_000,
        model: model.into(),
        input,
        cached,
        output,
        reasoning: None,
        turn: None,
    }
}
fn data(rows: Vec<Row>) -> Option<Loaded> {
    Some(Loaded {
        rows,
        ..Default::default()
    })
}

#[test]
fn normalize_each_host_once_and_never_mix_money_and_credits() -> Result<()> {
    let rates = Rates::parse(
        br#"
        [[rates]]
        host = "agy"
        model = "example-planner"
        unit = "USD"
        input = 2.0
        cached = 1.0
        output = 4.0
    "#,
    )?;
    let roster = [fixture(Host::Codex), fixture(Host::Agy)];
    let mut r = report::Report::new(1_700_000_400_000, Some(24), &rates, &roster);
    let mut codex = row("gpt-6.3-astra", 100, Some(70), 10);
    codex.reasoning = Some(8);
    codex.turn = Some(vec![4; 32]);
    r.member(&roster[0], data(vec![codex.clone(), codex]), "exact")?;
    r.member(
        &roster[1],
        data(vec![row("example-planner", 5, Some(150), 20)]),
        "exact",
    )?;
    let out = r.finish(None)?;
    let t = &out["totals"];
    assert_eq!(t["calls"], 3);
    assert_eq!(t["input_tokens"], 65);
    assert_eq!(t["cached_tokens"], 290);
    assert_eq!(t["output_tokens"], 40);
    assert_eq!(t["total_tokens"], 395);
    assert_eq!(t["reported_reasoning"], 2);
    assert_eq!(t["priced_calls"], 3);
    assert_eq!(out["roles"][0]["observed_turns"], 1);
    assert_eq!(
        t["costs"][0],
        json!({"unit":"credits","amount":0.0334,"input_amount":0.012,"cached_amount":0.0014,"output_amount":0.02})
    );
    assert_eq!(
        t["costs"][1],
        json!({"unit":"USD","amount":0.00024,"input_amount":0.00001,"cached_amount":0.00015,"output_amount":0.00008})
    );
    assert_eq!(
        out["trend"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["calls"].as_u64())
            .sum::<u64>(),
        3
    );
    Ok(())
}

#[test]
fn unknown_and_out_of_scope_counts_are_not_zero_cost() -> Result<()> {
    let rates = Rates::default();
    let agent = fixture(Host::Agy);
    let roster = [agent.clone(), fixture(Host::Codex)];
    let mut r = report::Report::new(1_700_000_400_000, None, &rates, &roster);
    let mut first = row("new-model", 123, Some(74), 4);
    first.at = agent.bound - 1;
    r.member(
        &agent,
        data(vec![first, row("new-model", 2, None, 3)]),
        "exact",
    )?;
    r.member(&roster[1], None, "unavailable")?;
    let out = r.finish(None)?;
    assert_eq!(out["roles"][1]["status"], "unavailable");
    assert!(out["roles"][1]["calls"].is_null());
    let t = &out["totals"];
    assert_eq!(t["calls"], 1);
    assert_eq!(t["partial"], true);
    assert_eq!(t["input_tokens"], 2);
    assert_eq!(t["output_tokens"], 3);
    assert!(t["cached_tokens"].is_null() && t["total_tokens"].is_null());
    assert_eq!(t["costs"], json!([]));
    assert_eq!(t["priced_calls"], 0);
    assert!(!out.to_string().contains(&agent.peer.to_string()));
    assert!(!out.to_string().contains(&agent.token));
    Ok(())
}

#[test]
fn rates_are_explicit_per_host_checked_and_optional() -> Result<()> {
    let single = r#"
        [[rates]]
        host='codex'
        model='gpt-6.3-astra'
        unit='CNY'
        input=2
        cached=0.1
        output=5
    "#;
    let loaded = Rates::parse(single.as_bytes())?;
    let (rate, source) = loaded.get(Host::Codex, "gpt-6.3-astra").unwrap();
    assert_eq!(source, "local");
    assert_eq!(rate.unit.label(), "CNY");
    assert_eq!(rate.cost(1_000_000, 0, 0), 2.);
    assert!(loaded.get(Host::Agy, "gpt-6.3-astra").is_none());
    let unknown = Rates::parse(single.replace("gpt-6.3-astra", UNKNOWN_CODEX).as_bytes())?;
    assert!(unknown.get(Host::Codex, UNKNOWN_CODEX).is_none());
    assert!(
        Rates::parse(b"codex_standard=false")?
            .get(Host::Codex, "gpt-6.3-astra")
            .is_none()
    );
    for invalid in [
        single.repeat(2),
        single.replace("0.1", "nan"),
        single.replace("0.1", "-1.0"),
        single.replace("CNY", "other"),
    ] {
        assert!(Rates::parse(invalid.as_bytes()).is_err());
    }
    Ok(())
}

// No body column exists. Both the legacy and classified query paths must
// work with routing metadata alone.
fn mailbox() -> Result<rusqlite::Connection> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE messages(
           seq INTEGER PRIMARY KEY,id TEXT UNIQUE NOT NULL,sender TEXT,dest TEXT,
           created INTEGER,route TEXT,parent TEXT UNIQUE
         );
         CREATE INDEX sent ON messages(sender,seq);",
    )?;
    Ok(db)
}

#[test]
fn multi_root_proof_must_survive_until_publication() -> Result<()> {
    let peer = fixture(Host::Codex).peer;
    let pins = [(peer, [1; 32])];
    confirm_sources(&[], |_| panic!("no second lookup for exact sources"))?;
    confirm_sources(&pins, |p| (p == peer).then_some([1; 32]))?;
    assert!(confirm_sources(&pins, |_| None).is_err());
    assert!(confirm_sources(&pins, |_| Some([2; 32])).is_err());
    Ok(())
}

fn member(name: &str, host: Host, bound: i64, after_seq: i64) -> Member {
    Member {
        role: name.into(),
        bound,
        after_seq,
        ..fixture(host)
    }
}

fn message(
    db: &rusqlite::Connection,
    seq: i64,
    at: i64,
    from: &Member,
    to: &Member,
    route: &str,
    parent: Option<i64>,
) -> Result<()> {
    db.execute(
        "INSERT INTO messages(seq,id,created,sender,dest,route,parent) VALUES(?,?,?,?,?,?,?)",
        rusqlite::params![
            seq,
            seq.to_string(),
            at,
            from.peer.to_string(),
            to.peer.to_string(),
            route,
            parent.map(|v| v.to_string())
        ],
    )?;
    Ok(())
}

#[test]
fn both_endpoints_and_the_reply_chain_must_belong_to_current_assignments() -> Result<()> {
    let db = mailbox()?;
    crate::intent::ensure_schema(&db)?;
    let lead = member("lead", Host::Codex, 100, 1);
    let dev = member("dev", Host::Agy, 200, 2);
    let qa = member("qa", Host::Codex, 400, 3);
    let roster = [lead.clone(), dev.clone(), qa.clone()];
    // Reject a stale sequence with a new timestamp, and a fresh sequence
    // with an old timestamp. A late reply cannot revive either generation.
    message(&db, 1, 450, &lead, &dev, "stored", None)?;
    message(&db, 2, 450, &dev, &lead, "stored", None)?;
    message(&db, 3, 199, &lead, &dev, "stored", None)?;
    message(&db, 4, 450, &dev, &lead, "stored", Some(3))?;
    message(&db, 5, 451, &lead, &dev, "stored", Some(4))?;
    message(&db, 6, 452, &lead, &dev, "stored", Some(2))?;
    message(&db, 7, 800, &dev, &qa, "stored", None)?;
    message(&db, 8, 460, &qa, &fixture(Host::Agy), "stored", None)?;
    message(&db, 9, 460, &lead, &lead, "stored", None)?;
    message(&db, 10, 200, &dev, &lead, "hook_notice", None)?;
    message(&db, 11, 400, &lead, &dev, "stored", Some(10))?;
    message(&db, 12, 411, &dev, &qa, "silent", None)?;
    message(&db, 13, 420, &qa, &dev, "retry_pending", None)?;
    message(&db, 14, 500, &lead, &qa, "stored", None)?;
    db.execute(
        "INSERT INTO hiai_message_kinds(message_id,kind,silent) VALUES('14','info',1)",
        [],
    )?;
    db.execute_batch("PRAGMA query_only=ON")?;
    let rates = Rates::default();
    let mut report = report::Report::new(500, None, &rates, &roster);
    for m in &roster {
        report.member(m, None, "unavailable")?;
    }
    let comm = workload::read(&db, &roster, report.span)?;
    let view = report.finish(Some(comm))?;
    let w = &view["workload"]["window"];
    let c = &view["workload"]["common"];
    assert_eq!(w["from_ms"], 100);
    assert_eq!(c["from_ms"], 400);
    assert_eq!(w["messages"], 5);
    assert_eq!(w["lead_messages"], 3);
    assert_eq!(w["lateral_messages"], 2);
    assert_eq!(c["messages"], 4);
    assert_eq!(c["lead_messages"], 2);
    assert_eq!(c["lateral_messages"], 2);
    let d = &w["roles"][1];
    assert_eq!(d["sent"], 2);
    assert_eq!(d["received"], 2);
    assert_eq!(d["requests_sent"], 1);
    assert_eq!(d["requests_received"], 1);
    assert_eq!(d["partners"], 2);
    assert_eq!(w["roles"][0]["requests_sent"], 0);
    assert_eq!(c["roles"][1]["requests_sent"], 0);
    assert_eq!(c["roles"][1]["received"], 2);
    assert!(w["partial"] == true && d["calls"].is_null());
    let serialized = view.to_string();
    for m in &roster {
        assert!(!serialized.contains(&m.peer.to_string()));
        assert!(!serialized.contains(&m.token));
    }
    Ok(())
}

#[test]
fn selected_period_clips_messages_but_not_valid_reply_ancestry_and_never_infers_a_lead()
-> Result<()> {
    let db = mailbox()?;
    let mut a = member("Lead", Host::Codex, 100, 0);
    let b = member("other", Host::Agy, 200, 0);
    a.title = "lead".to_owned();
    message(&db, 1, 290, &a, &b, "stored", None)?;
    message(&db, 2, 300, &b, &a, "stored", Some(1))?;
    message(&db, 3, 340, &b, &a, "silent", None)?;
    message(&db, 4, 350, &a, &b, "stored", None)?;
    let roster = [a, b];
    let rates = Rates::default();
    let mut report = report::Report::new(3_600_300, Some(1), &rates, &roster);
    for m in &roster {
        report.member(
            m,
            Some(Loaded {
                has_evidence: true,
                ..Default::default()
            }),
            "exact",
        )?;
    }
    let comm = workload::read(&db, &roster, report.span)?;
    let view = report.finish(Some(comm))?;
    let w = &view["workload"]["window"];
    assert_eq!(w, &view["workload"]["common"]);
    assert_eq!(w["messages"], 3);
    assert!(w["lead_messages"].is_null() && w["lateral_messages"].is_null());
    assert_eq!(w["roles"][1]["sent"], 2);
    assert_eq!(w["roles"][1]["partners"], 1);
    assert_eq!(w["roles"][1]["requests_sent"], 0);
    assert_eq!(w["roles"][1]["requests_received"], 1);
    assert_eq!(w["roles"][1]["calls"], 0);
    assert_eq!(w["roles"][1]["active_hours"], 0);
    assert_eq!(w["partial"], false);
    Ok(())
}

#[test]
fn distinct_hours_turns_and_coverage_use_the_same_rows_for_both_views() -> Result<()> {
    let db = mailbox()?;
    let rates = Rates::default();
    let hour = 3_600_000;
    let members = [
        member("early", Host::Codex, hour - 2, 0),
        member("late", Host::Agy, 2 * hour, 0),
        member("absent", Host::Codex, hour, 0),
    ];
    let mut report = report::Report::new(3 * hour, None, &rates, &members);
    let events = [
        hour - 3,
        hour - 2,
        hour,
        hour + 1,
        2 * hour,
        3 * hour,
        3 * hour + 1,
    ]
    .into_iter()
    .map(|at| Row {
        at,
        turn: Some(vec![if at < 2 * hour { 1 } else { 2 }; 32]),
        ..row("gpt-6.3-astra", 100, Some(70), 10)
    })
    .collect();
    report.member(&members[0], data(events), "bound_session")?;
    report.member(&members[1], data(vec![]), "exact")?;
    report.member(&members[2], None, "membership_unverified")?;
    let comm = workload::read(&db, &members, report.span)?;
    let view = report.finish(Some(comm))?;
    let selected = &view["workload"]["window"]["roles"];
    let common = &view["workload"]["common"]["roles"];
    assert_eq!(selected[0]["calls"], 5);
    assert_eq!(selected[0]["active_hours"], 4);
    assert_eq!(selected[0]["observed_turns"], 2);
    assert_eq!(selected[0]["first_ms"], hour - 2);
    assert_eq!(selected[0]["last_ms"], 3 * hour);
    assert_eq!(common[0]["first_ms"], 2 * hour);
    assert_eq!(common[0]["calls"], 2);
    assert_eq!(common[0]["active_hours"], 2);
    assert_eq!(common[0]["observed_turns"], 1);
    assert_eq!(common[0]["input_tokens"], 60);
    assert_eq!(common[0]["cached_tokens"], 140);
    assert_eq!(common[0]["total_tokens"], 220);
    for roles in [&view["roles"], selected, common] {
        assert_eq!(roles[0]["coverage"], "bound_session");
        assert_eq!(roles[1]["coverage"], "exact");
        assert_eq!(roles[2]["coverage"], "membership_unverified");
        assert_eq!(roles[2]["status"], "unavailable");
        for i in [1, 2] {
            assert!(roles[i]["calls"].is_null() && roles[i]["observed_turns"].is_null());
            assert!(roles[i]["active_hours"].is_null() && roles[i]["partial"] == true);
        }
    }
    assert_eq!(view["workload"]["common"]["messages"], 0);
    assert_eq!(view["workload"]["common"]["partial"], true);
    Ok(())
}
