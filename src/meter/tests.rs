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
    let mut r = report::Report::new(1_700_000_400_000, Some(24), &rates);
    let mut codex = row("gpt-6.3-astra", 100, Some(70), 10);
    codex.reasoning = Some(8);
    codex.turn = Some(vec![4; 32]);
    r.member(&fixture(Host::Codex), data(vec![codex.clone(), codex]))?;
    r.member(
        &fixture(Host::Agy),
        data(vec![row("example-planner", 5, Some(150), 20)]),
    )?;
    let out = r.finish()?;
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
    let mut r = report::Report::new(1_700_000_400_000, None, &rates);
    let agent = fixture(Host::Agy);
    let mut first = row("new-model", 123, Some(74), 4);
    first.at = agent.bound - 1;
    r.member(&agent, data(vec![first, row("new-model", 2, None, 3)]))?;
    r.member(&fixture(Host::Codex), None)?;
    let out = r.finish()?;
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
