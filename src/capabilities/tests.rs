use super::*;
use uuid::Uuid;

fn pin(role: &str) -> Pin {
    Pin {
        role: role.to_owned(),
        address: format!("codex:{}", Uuid::new_v4()),
        binding: Uuid::new_v4().to_string(),
        managed: false,
    }
}

fn entry(name: &str, skills: &[&str], limit: Option<u8>) -> Entry {
    Entry {
        pin: pin(name),
        eligible: true,
        title: "demo".into(),
        host: "codex",
        version: 1,
        load: 0,
        reserved: 0,
        card: Card {
            skills: skills.iter().map(|s| s.to_string()).collect(),
            capacity: limit,
            available: true,
            summary: String::new(),
            revision: 0,
        },
    }
}

#[test]
fn guard_the_only_specialist_and_reserve_later_manual_assignments() -> Result<()> {
    let simple = json!({"to":"auto","skills":[" A "]});
    let hard = json!({"to":"auto","skills":["a","b"]});
    let fixed = json!({"to":"@alpha"});
    let pool = || Pool {
        actor: pin("owner"),
        entries: vec![
            entry("alpha", &["a", "b"], Some(1)),
            entry("beta", &["a"], Some(1)),
        ],
    };
    for last in [&hard, &fixed] {
        let plan = pool().assignments(&[&simple, last])?;
        assert_eq!(plan[0].0.role, "beta");
        assert_eq!(plan[1].0.role, "alpha");
        assert_eq!(plan[0].1.as_ref().unwrap().skills, ["a"]);
    }
    assert!(pool().assignments(&[&simple, &hard, &simple]).is_err());
    assert!(pool().assignments(&[&hard, &hard]).is_err());
    Ok(())
}

#[test]
fn prefer_light_load_then_exact_role_and_never_infer_capability() -> Result<()> {
    let mut p = Pool {
        actor: pin("requester"),
        entries: vec![
            entry("z", &["sql"], None),
            entry("a", &["sql"], None),
            entry("sql", &[], None),
        ],
    };
    let sql = json!({"to":"auto","skills":["SQL"]});
    let choice = p.assignments(&[&sql, &sql, &sql])?;
    assert_eq!(
        choice.iter().map(|v| v.0.role.as_str()).collect::<Vec<_>>(),
        ["a", "z", "a"]
    );
    p.actor = p.entries[0].pin.clone();
    p.entries[1].card.available = false;
    assert!(p.assignments(&[&sql]).is_err());
    p.entries[1].card.available = true;
    p.entries[1].pin.managed = true;
    assert!(p.assignments(&[&sql]).is_err());
    assert!(p.assignments(&[&json!({"to":"auto","skills":[]})]).is_err());
    assert!(
        p.assignments(&[&json!({"to":"@sql","skills":["sql"]})])
            .is_err()
    );
    Ok(())
}

#[test]
fn template_metadata_does_not_rotate_an_existing_roster() -> Result<()> {
    let base = "version=1\n[team]\nname='demo'\n[[members]]\nrole='dev'\nharness='codex'\nmode='existing'\ninstructions='test'\n";
    let parse = crate::team_registry::parse;
    let declared = format!("{base}skills=['Rust','SQL']\ncapacity=2\n");
    assert_eq!(
        serde_json::to_string(&parse(base)?)?,
        serde_json::to_string(&parse(&declared)?)?
    );
    for bad in [
        "capacity=0",
        "capacity=65",
        "skills=['SQL',' sql ']",
        "skills=['']",
        "skills=5",
        "skillsx=['a']",
    ] {
        assert!(parse(&format!("{base}{bad}")).is_err());
    }
    Ok(())
}
