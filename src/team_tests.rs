//! Exercise the production startup, snapshot, and routing paths against disposable
//! on-disk mailboxes. Only the handshake transport is replaced.
use crate::{
    identity::{Host, Peer},
    store::Store,
    team::{self, Exchange},
    team_registry as registry,
};
use anyhow::{Result, bail};
use serde_json::Value;
use std::{fs, path::Path, time::Duration};
use tempfile::TempDir;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(2);
const PAIR: &str = r#"version=1
[team]
name="编审组"
[[members]]
role="writer"
title="撰稿人"
harness="codex"
instructions="写初稿"
[[members]]
role="review"
title="审查员"
harness="agy"
instructions="检查初稿"
"#;

fn project(config: Option<&str>) -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    if let Some(text) = config {
        team::write_config(&db.root, None, text).unwrap();
    }
    (dir, db)
}

fn answer(prompt: &str) -> &str {
    prompt
        .lines()
        .last()
        .unwrap()
        .strip_prefix("Required response: ")
        .unwrap()
}

fn ready(
    _: &Path,
    host: Host,
    prior: Option<Peer>,
    prompt: &str,
    timeout: Duration,
) -> Result<(Peer, String)> {
    assert_eq!(timeout, TIMEOUT);
    let response = answer(prompt);
    let fields: Vec<_> = response.split_whitespace().collect();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], "READY");
    assert!(Uuid::parse_str(fields[2]).is_ok());
    let peer = prior.unwrap_or_else(|| Peer {
        host,
        id: Uuid::new_v4(),
    });
    assert_eq!(peer.host, host);
    Ok((peer, response.into()))
}

fn no_exchange(_: &Path, _: Host, _: Option<Peer>, _: &str, _: Duration) -> Result<(Peer, String)> {
    panic!("unexpected attempt to contact a model")
}

#[test]
fn stale_workbench_confirmations_cannot_replace_or_disable_a_new_team() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    let initial = start(&db, &ready)?;
    let old = initial["team"]["revision"].as_str().unwrap();
    let new = team::start_with(&db, Some(PAIR), TIMEOUT, false, true, &ready)?;
    let replacement = team::lookup(&db, "writer")?;
    assert_ne!(new["team"]["revision"], old);
    assert!(team::stop_at(&db, Some(old)).is_err());
    let stale = team::Expected::Panel {
        config: PAIR,
        revision: Some(old),
    };
    let error = team::start_impl(
        &db,
        Some(stale),
        TIMEOUT,
        false,
        true,
        None,
        Some(&no_exchange),
    )
    .unwrap_err();
    assert!(error.to_string().contains("版本"));
    assert_eq!(team::lookup(&db, "writer")?, replacement);
    Ok(())
}

fn start(db: &Store, exchange: &Exchange) -> Result<Value> {
    team::start_with(db, None, TIMEOUT, false, false, exchange)
}

fn native(db: &Store, host: Host, source: &str) -> Result<Peer> {
    let p = Peer {
        host,
        id: Uuid::new_v4(),
    };
    db.register(p, "active", source)?;
    Ok(p)
}

fn desktop_pair() -> String {
    PAIR.replace("harness=", "mode=\"desktop\"\nharness=")
}

fn simulated_project(_: &Store, m: &registry::Member, timeout: Duration) -> Result<String> {
    assert_eq!(m.provision, registry::Provision::Desktop);
    assert_eq!(timeout, TIMEOUT);
    Ok(format!("mock-{}", m.harness.as_str()))
}

fn simulated_desktop(
    db: &Store,
    m: &registry::Member,
    timeout: Duration,
    project_id: &str,
) -> Result<(Peer, i64)> {
    assert_eq!(m.provision, registry::Provision::Desktop);
    assert_eq!(timeout, TIMEOUT);
    assert_eq!(project_id, format!("mock-{}", m.harness.as_str()));
    let host = if m.harness == Host::Codex {
        Host::Codex
    } else {
        Host::Agy
    };
    let p = native(db, host, "hook")?;
    let stamp = crate::store::now();
    db.conn.execute(
        "UPDATE hiai_team_bindings SET active=0 WHERE role=?",
        [&m.role],
    )?;
    db.conn.execute(
        "INSERT INTO hiai_desktop_created(address,created_ms) VALUES(?,?)",
        rusqlite::params![p.to_string(), stamp],
    )?;
    db.conn.execute(
        "INSERT INTO hiai_desktop_membership(address,project_id,project_name,root,verified_ms) VALUES(?,?,?,?,?)",
        rusqlite::params![p.to_string(),project_id,crate::desktop_project::name(&db.root)?,
            crate::desktop_project::display(&db.root)?,stamp],
    )?;
    db.conn.execute(
        "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,?,0,?)",
        rusqlite::params![m.role, p.to_string(), stamp, Uuid::new_v4().to_string()],
    )?;
    Ok((p, stamp))
}

fn no_launchers() -> team::Launchers<'static> {
    team::Launchers {
        send: Some(&no_exchange),
        preflight: |_, _| panic!("unexpected desktop preflight"),
        prepare: |_, _, _| panic!("unexpected desktop project creation"),
        provision: |_, _, _, _| panic!("unexpected desktop creation"),
    }
}

#[test]
fn successful_desktop_before_a_failed_member_never_publishes_partial_routes() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let old = team::raw_revision(&db)?;
    let prior = team::lookup(&db, "writer")?;
    let updated = PAIR
        .replacen("harness=", "mode=\"desktop\"\nharness=", 1)
        .replace("检查初稿", "审查修订");
    team::write_config(&db.root, Some(PAIR), &updated)?;
    let launch = team::Launchers {
        preflight: |_, _| Ok(()),
        prepare: simulated_project,
        provision: simulated_desktop,
        send: Some(&|_, host, _, _, _| {
            assert_eq!(host, Host::AgyCli);
            bail!("second failure")
        }),
    };
    assert!(team::start_using(&db, None, TIMEOUT, false, false, None, launch).is_err());
    assert_eq!(team::raw_revision(&db)?, old);
    let retained = crate::native_roles::pins(&db.conn)?[0].peer;
    assert!(team::checked(&db, prior).is_err());
    assert!(team::lookup(&db, "writer").is_err());
    assert!(team::lookup(&db, "review").is_err());
    let retry = team::Launchers {
        send: Some(&ready),
        ..no_launchers()
    };
    team::start_using(&db, None, TIMEOUT, false, false, None, retry)?;
    assert_eq!(team::lookup(&db, "writer")?, retained);
    assert!(!team::managed(&db, retained)?);
    Ok(())
}

#[test]
fn requests_for_native_roles_never_publish_unpinned_managed_peers() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let previous = registry::bindings(&db.conn)?;
    let verified = previous
        .iter()
        .map(|b| (b.peer, b.verified_ms))
        .collect::<Vec<_>>();
    for mode in ["desktop", "existing"] {
        let spec =
            registry::parse(&PAIR.replacen("harness=", &format!("mode=\"{mode}\"\nharness="), 1))?;
        assert!(
            registry::publish_with(&db.conn, Some(&db.root), &spec, &verified, |_| panic!(
                "invalid plan reached publish"
            ))
            .is_err()
        );
        assert_eq!(registry::bindings(&db.conn)?, previous);
    }
    Ok(())
}

#[test]
fn late_unbound_existing_stops_both_desktop_and_managed_before_any_launch() -> Result<()> {
    for first in ["managed", "desktop"] {
        let text = PAIR
            .replace(
                "role=\"writer\"",
                &format!("role=\"writer\"\nmode=\"{first}\""),
            )
            .replace("role=\"review\"", "role=\"review\"\nmode=\"existing\"");
        let (_dir, db) = project(Some(&text));
        let err =
            team::start_using(&db, None, TIMEOUT, false, false, None, no_launchers()).unwrap_err();
        assert!(err.to_string().contains("绑定"));
        let row = team::status(&db)?;
        assert_eq!(row["members"][1]["mode"], "pending");
        assert_eq!(row["members"][1]["phase"], "needs_binding");
        assert!(team::raw_revision(&db)?.is_none());
        assert!(registry::bindings(&db.conn)?.is_empty());
    }
    Ok(())
}

#[test]
fn desktop_projects_prepared_once_per_harness_after_all_preflights() -> Result<()> {
    for text in [
        desktop_pair().replace("\"agy\"", "\"codex\""),
        desktop_pair().replace("\"codex\"", "\"agy-cli\""),
    ] {
        let (_dir, db) = project(Some(&text));
        db.conn.execute_batch(
            "CREATE TEMP TABLE checks(role TEXT PRIMARY KEY);
            CREATE TEMP TABLE projects(host TEXT PRIMARY KEY);",
        )?;
        let launch = team::Launchers {
            preflight: |db, m| {
                db.conn
                    .execute("INSERT INTO checks(role) VALUES(?)", [&m.role])?;
                Ok(())
            },
            prepare: |db, m, t| {
                let n: i64 = db
                    .conn
                    .query_row("SELECT COUNT(*) FROM checks", [], |r| r.get(0))?;
                assert_eq!(n, 2);
                db.conn
                    .execute("INSERT INTO projects(host) VALUES(?)", [m.harness.as_str()])?;
                simulated_project(db, m, t)
            },
            provision: simulated_desktop,
            ..no_launchers()
        };
        let up = team::start_using(&db, None, TIMEOUT, false, false, None, launch)?;
        assert_eq!(up["created"], 2);
        let n: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
        assert_eq!(n, 1);
        let repeat = team::start_using(&db, None, TIMEOUT, false, false, None, no_launchers())?;
        assert_eq!(repeat["reused"], 2);
    }
    Ok(())
}

#[test]
fn second_project_conflict_prevents_all_sessions_including_earlier_managed_role() -> Result<()> {
    let text = desktop_pair().replacen(
        "[[members]]",
        "[[members]]\nrole='first'\nharness='codex'\ninstructions='managed'\n[[members]]",
        1,
    );
    let (_dir, db) = project(Some(&text));
    db.conn
        .execute_batch("CREATE TEMP TABLE prepared(host TEXT PRIMARY KEY)")?;
    let launch = team::Launchers {
        preflight: |_, _| Ok(()),
        prepare: |db, m, t| {
            db.conn
                .execute("INSERT INTO prepared(host) VALUES(?)", [m.harness.as_str()])?;
            if m.harness == Host::AgyCli {
                bail!("second workspace conflict")
            }
            simulated_project(db, m, t)
        },
        ..no_launchers()
    };
    let err = team::start_using(&db, None, TIMEOUT, false, false, None, launch).unwrap_err();
    assert!(
        err.to_string().contains("second workspace conflict"),
        "{err}"
    );
    let n: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM prepared", [], |r| r.get(0))?;
    assert_eq!(n, 2);
    assert!(team::raw_revision(&db)?.is_none());
    assert!(crate::native_roles::pins(&db.conn)?.is_empty());
    assert!(db.sessions()?.iter().all(|s| s.source == "operator"));
    Ok(())
}

#[test]
fn desktop_creation_publishes_as_native_exactly_once_even_on_verify_and_fresh() -> Result<()> {
    let text = desktop_pair();
    let (_dir, db) = project(Some(&text));
    let launch = team::Launchers {
        preflight: |_, _| Ok(()),
        prepare: simulated_project,
        provision: simulated_desktop,
        ..no_launchers()
    };
    let initial = team::start_using(&db, None, TIMEOUT, false, false, None, launch)?;
    assert_eq!(initial["created"], 2);
    assert_eq!(initial["handshakes"], 0);
    assert_eq!(initial["team"]["native_count"], 2);
    for row in initial["team"]["members"].as_array().unwrap() {
        assert_eq!(row["mode"], "native");
        assert_eq!(row["provision"], "desktop");
        let info = &row["desktop_project"];
        assert_eq!(
            info["id"],
            format!("mock-{}", row["harness"].as_str().unwrap())
        );
        assert_eq!(info["name"], crate::desktop_project::name(&db.root)?);
        assert_eq!(info["path"], crate::desktop_project::display(&db.root)?);
        assert_eq!(info["verified_ms"], row["bound_ms"]);
    }
    let writer = team::lookup(&db, "writer")?;
    let review = team::lookup(&db, "review")?;
    assert_eq!(review.host, Host::Agy);
    for (verify, fresh) in [(false, false), (true, false), (false, true)] {
        let again = team::start_using(&db, None, TIMEOUT, verify, fresh, None, no_launchers())?;
        assert_eq!(again["created"], 0);
        assert_eq!(team::lookup(&db, "writer")?, writer);
        assert_eq!(team::lookup(&db, "review")?, review);
    }
    assert!(registry::bindings(&db.conn)?.is_empty());
    assert!(!team::managed(&db, writer)?);
    Ok(())
}

#[test]
fn desktop_failure_is_visible_and_manual_binding_retires_old_intent() -> Result<()> {
    let text = desktop_pair();
    let (_dir, mut db) = project(Some(&text));
    let launch = team::Launchers {
        preflight: |_, _| Ok(()),
        prepare: simulated_project,
        provision: |db, m, _, _| {
            assert_eq!(m.role, "writer");
            db.conn.execute("INSERT INTO hiai_desktop_requests(role,host,nonce,phase,updated_ms) VALUES('writer','codex','abc','sending',1)",[])?;
            bail!("no receipt")
        },
        ..no_launchers()
    };
    let first = team::start_using(&db, None, TIMEOUT, false, false, None, launch).unwrap_err();
    assert!(first.to_string().contains("no receipt"));
    let info = team::status(&db)?;
    assert_eq!(info["members"][0]["phase"], "pending_desktop");
    assert_eq!(info["members"][0]["desktop_pending"]["phase"], "sending");
    assert!(team::raw_revision(&db)?.is_none());
    let retry = team::Launchers {
        preflight: crate::desktop::preflight,
        ..no_launchers()
    };
    assert!(team::start_using(&db, None, TIMEOUT, false, false, None, retry).is_err());
    let peer = native(&db, Host::Codex, "cli")?;
    let revised = text.replacen("desktop", "existing", 1);
    let _gate = team::gate(&db.root, true)?;
    crate::native_roles::save_plan(
        &mut db,
        Some(&text),
        &revised,
        None,
        &[selection("writer", Some(peer), None)],
    )?;
    let after = team::status(&db)?;
    assert_eq!(after["members"][0]["provision"], "existing");
    assert!(after["members"][0]["desktop_pending"].is_null());
    Ok(())
}

fn selection(role: &str, p: Option<Peer>, token: Option<&str>) -> crate::native_roles::Selection {
    crate::native_roles::Selection {
        role: role.into(),
        address: p.map(|p| p.to_string()),
        token: token.map(str::to_owned),
    }
}

#[test]
fn bulk_assignment_can_save_new_roles_swap_peers_and_reject_stale_changes_atomically() -> Result<()>
{
    use crate::native_roles::{pins, save_plan};
    let text = PAIR
        .replace("\"agy\"", "\"codex\"")
        .replace("harness=", "mode=\"existing\"\nharness=");
    let (_dir, mut db) = project(None);
    let a = native(&db, Host::Codex, "hook")?;
    let b = native(&db, Host::Codex, "cli")?;
    let invalid = native(&db, Host::Agy, "hook")?;
    let ended = native(&db, Host::Codex, "cli")?;
    db.register(ended, "ended", "hook")?;
    let foreign = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    {
        let _gate = team::gate(&db.root, true)?;
        for bad in [a, invalid, ended, foreign] {
            let selection = [
                selection("writer", Some(a), None),
                selection("review", Some(bad), None),
            ];
            assert!(save_plan(&mut db, None, &text, None, &selection).is_err());
            assert!(pins(&db.conn)?.is_empty());
            assert!(team::config(&db.root)?.is_none());
        }
        save_plan(
            &mut db,
            None,
            &text,
            None,
            &[
                selection("writer", Some(a), None),
                selection("review", Some(b), None),
            ],
        )?;
    }
    let first = start(&db, &no_exchange)?;
    let rev = first["team"]["revision"].as_str();
    let ta = first["team"]["members"][0]["binding_token"].as_str();
    let tb = first["team"]["members"][1]["binding_token"].as_str();
    assert!(ta.is_some() && tb.is_some());
    let pair = [
        selection("writer", Some(b), ta),
        selection("review", Some(a), tb),
    ];
    let revised = text.replace("编审组", "编审组二");
    {
        let _gate = team::gate(&db.root, true)?;
        assert!(save_plan(&mut db, Some("stale"), &revised, rev, &pair).is_err());
        assert!(save_plan(&mut db, Some(&text), &revised, None, &pair).is_err());
        let wrong = [
            selection("writer", Some(b), ta),
            selection("review", Some(a), Some("expired")),
        ];
        assert!(save_plan(&mut db, Some(&text), &revised, rev, &wrong).is_err());
        assert!(save_plan(&mut db, Some(&text), &revised, rev, &pair[..1]).is_err());
        assert_eq!(team::lookup(&db, "writer")?, a);
        assert_eq!(team::lookup(&db, "review")?, b);
        assert_eq!(team::config(&db.root)?.as_deref(), Some(text.as_str()));
        save_plan(&mut db, Some(&text), &revised, rev, &pair)?;
        assert_eq!(team::config(&db.root)?.as_deref(), Some(revised.as_str()));
        assert!(team::lookup(&db, "writer").is_err());
    }
    start(&db, &no_exchange)?;
    assert_eq!(team::lookup(&db, "writer")?, b);
    assert_eq!(team::lookup(&db, "review")?, a);
    let published = team::status(&db)?;
    let token = published["members"][0]["binding_token"].as_str();
    let updated = revised.replacen("existing", "managed", 1);
    let _gate = team::gate(&db.root, true)?;
    save_plan(
        &mut db,
        Some(&revised),
        &updated,
        published["revision"].as_str(),
        &[selection("writer", None, token)],
    )?;
    let kept = pins(&db.conn)?;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].peer, a);
    assert_eq!(team::status(&db)?["members"][0]["provision"], "managed");
    Ok(())
}

#[test]
fn native_role_overrides_without_taking_ownership_and_restores_original() -> Result<()> {
    use crate::native_roles as nr;
    let (_tmp, mut db) = project(Some(PAIR));
    let original = start(&db, &ready)?;
    let writer = team::lookup(&db, "writer")?;
    let review = team::lookup(&db, "review")?;
    let chosen = native(&db, Host::Codex, "hook")?;
    assert!(nr::change(&mut db, "review", Some(chosen), None).is_err());
    assert!(nr::change(&mut db, "writer", Some(writer), None).is_err());
    let update = nr::change(&mut db, "@撰稿人", Some(chosen), None)?;
    assert_ne!(update["team"]["revision"], original["team"]["revision"]);
    assert_eq!(team::lookup(&db, "@writer")?, chosen);
    assert_eq!(team::lookup(&db, "review")?, review);
    assert!(team::checked(&db, writer).is_err());
    assert!(team::checked(&db, chosen)?.is_none());
    assert!(!team::managed(&db, chosen)?);
    assert!(db.resolve("@writer", chosen).is_err());
    assert_eq!(nr::active_member(&db, chosen)?.unwrap().role, "writer");
    assert_eq!(start(&db, &no_exchange)?["handshakes"], 0);
    assert_eq!(
        nr::change(&mut db, "writer", Some(chosen), None)?["changed"],
        false
    );
    let panel = nr::Expected {
        config: PAIR,
        revision: original["team"]["revision"].as_str(),
        token: None,
    };
    assert!(nr::change(&mut db, "writer", None, Some(panel)).is_err());
    nr::change(&mut db, "writer", None, None)?;
    assert_eq!(team::lookup(&db, "writer")?, writer);
    assert!(!team::managed(&db, chosen)?);
    Ok(())
}

#[test]
fn native_roles_work_before_start_and_are_never_resumed_as_managed_threads() -> Result<()> {
    use crate::native_roles as nr;
    let (_tmp, mut db) = project(Some(PAIR));
    let writer = native(&db, Host::Codex, "hook")?;
    let review = native(&db, Host::Agy, "hook")?;
    nr::change(&mut db, "writer", Some(writer), None)?;
    nr::change(&mut db, "review", Some(review), None)?;
    assert!(team::lookup(&db, "writer").is_err());
    assert_eq!(start(&db, &no_exchange)?["handshakes"], 0);
    assert_eq!(team::lookup(&db, "review")?, review);
    assert_eq!(team::stop(&db)?["count"], 2);
    assert_eq!(team::status(&db)?["state"], "stopped");
    assert!(team::lookup(&db, "writer").is_err());
    assert_eq!(start(&db, &no_exchange)?["created"], 0);
    team::start_with(&db, None, TIMEOUT, true, false, &no_exchange)?;
    team::start_with(&db, None, TIMEOUT, false, true, &no_exchange)?;
    assert!(
        team::start_impl(
            &db,
            None,
            TIMEOUT,
            false,
            false,
            Some("writer"),
            Some(&no_exchange)
        )
        .is_err()
    );
    assert_eq!(team::lookup(&db, "writer")?, writer);
    nr::change(&mut db, "review", None, None)?;
    let result = start(&db, &ready)?;
    assert_eq!(result["created"], 1);
    assert_eq!(result["handshakes"], 1);
    assert_eq!(team::lookup(&db, "writer")?, writer);
    assert_ne!(team::lookup(&db, "review")?, review);
    Ok(())
}

#[test]
fn short_host_names_exclude_owned_active_and_retired_addresses_before_limit() -> Result<()> {
    let (_tmp, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let operator = team::operator_id(&db)?.unwrap();
    let old = registry::bindings(&db.conn)?;
    team::start_with(&db, None, TIMEOUT, false, true, &ready)?;
    // Simulate missing wrapper flags and old bindings predating the ownership table.
    db.conn
        .execute("UPDATE peers SET source='hook' WHERE source='team'", [])?;
    db.conn.execute("DELETE FROM hiai_team_owned", [])?;
    for previous in old {
        let host = previous.peer.host;
        let short = host.as_str();
        let current = db.resolve(&previous.member.role, operator)?;
        assert_ne!(current, previous.peer);
        assert_eq!(db.resolve(&current.to_string(), operator)?, current);
        assert!(team::checked(&db, current)?.is_some());
        assert!(team::checked(&db, previous.peer).is_err());
        // Both retired and active bindings should remain absent from host aliases.
        assert!(db.resolve(short, operator).is_err());
        let pending = native(&db, host, "cli")?;
        db.conn.execute(
            "INSERT INTO hiai_team_owned(address,role,observed_ms) VALUES(?,'pending',1)",
            [pending.to_string()],
        )?;
        assert!(team::checked(&db, pending).is_err());
        let actual = native(&db, host, "hook")?;
        assert_eq!(db.resolve(short, operator)?, actual);
        let other = native(&db, host, "cli")?;
        assert!(db.resolve(short, operator).is_err());
        assert_eq!(db.resolve(short, other)?, actual);
    }
    Ok(())
}

#[test]
fn legacy_mailboxes_need_no_team_tables_to_exclude_source_team() -> Result<()> {
    let (_tmp, mut db) = project(None);
    let sender = native(&db, Host::Agy, "cli")?;
    let legacy = native(&db, Host::Codex, "team")?;
    assert!(db.resolve("codex", sender).is_err());
    let normal = native(&db, Host::Codex, "cli")?;
    assert_eq!(db.resolve("codex", sender)?, normal);
    let event =
        serde_json::json!({"session_id":legacy.id.to_string(),"hook_event_name":"SessionEnd"});
    let result = crate::hook::run(
        &mut db,
        Host::Codex,
        &serde_json::to_vec(&event)?,
        false,
        1,
        None,
    )?;
    assert_eq!(result, serde_json::json!({}));
    assert_eq!(db.state(legacy)?.as_deref(), Some("active"));
    assert_eq!(Store::inspect(&db.root)?.resolve("codex", sender)?, normal);
    assert!(!team::present(&db.conn)?);
    Ok(())
}

#[test]
fn native_hooks_cannot_register_or_claim_for_team_sessions() -> Result<()> {
    let (_tmp, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let from = team::operator_id(&db)?.unwrap();
    let pending = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    db.conn.execute(
        "INSERT INTO hiai_team_owned(address,role,observed_ms) VALUES(?,'pending',1)",
        [pending.to_string()],
    )?;
    let startup =
        serde_json::json!({"hook_event_name":"SessionStart","session_id":pending.id.to_string()});
    let out = crate::hook::run(
        &mut db,
        Host::Codex,
        &serde_json::to_vec(&startup)?,
        false,
        1,
        None,
    )?;
    assert_eq!(out, serde_json::json!({}));
    assert!(db.state(pending)?.is_none());
    for b in registry::bindings(&db.conn)? {
        let to = b.peer;
        let (msg, _) = db.record(crate::store::Outgoing {
            from,
            to,
            body: "managed only",
            parent: None,
            request_key: None,
            wait: Duration::ZERO,
            lease: None,
            resume: None,
        })?;
        let (host, event) = if to.host == Host::Codex {
            (
                Host::Codex,
                serde_json::json!({"hook_event_name":"PostToolUse","session_id":to.id.to_string()}),
            )
        } else {
            (
                Host::Agy,
                serde_json::json!({"hookEventName":"PreInvocation","conversationId":to.id.to_string(),
                "transcriptPath":"C:/Users/test/.gemini/antigravity-cli/brain/session.jsonl"}),
            )
        };
        let bytes = serde_json::to_vec(&event)?;
        for watch in [false, true] {
            if watch && host != Host::Codex {
                continue;
            }
            let got = crate::hook::run(&mut db, host, &bytes, watch, 1, None)?;
            assert_eq!(got, serde_json::json!({}));
            assert!(db.get(to, &msg.id)?.noticed_ms.is_none());
            assert_eq!(db.state(to)?.as_deref(), Some("present"));
        }
    }
    Ok(())
}

#[test]
fn empty_missing_invalid_and_stale_inputs_do_not_provision() -> Result<()> {
    let (_dir, db) = project(None);
    assert_eq!(team::status(&db)?["state"], "empty");
    assert!(start(&db, &no_exchange).is_err());
    assert_eq!(team::stop(&db)?["count"], 0);
    assert!(team::lookup(&db, "@writer").is_err());
    let p = db.root.join("team.toml");
    for input in [
        "".to_owned(),
        PAIR.replace("review\"", "writer\""),
        PAIR.replace("agy\"", "invalid\""),
    ] {
        fs::write(&p, input)?;
        assert!(start(&db, &no_exchange).is_err());
    }
    fs::write(&p, PAIR)?;
    assert!(team::start_with(&db, Some("outdated"), TIMEOUT, false, false, &no_exchange).is_err());
    assert_eq!(team::status(&db)?["state"], "draft");
    assert!(db.sessions()?.is_empty());
    assert!(!team::present(&db.conn)?);
    Ok(())
}

#[test]
fn sample_persists_across_connections_and_second_start_is_free() -> Result<()> {
    let (_dir, db) = project(Some(team::SAMPLE));
    let spec = registry::parse(team::SAMPLE)?;
    let started = team::start_with(&db, Some(team::SAMPLE), TIMEOUT, false, false, &ready)?;
    assert_eq!(started["created"], spec.members.len());
    assert_eq!(started["handshakes"], spec.members.len());
    let operator = team::operator_id(&db)?.unwrap();
    assert_eq!(operator.host, Host::Operator);
    let previous = team::raw_revision(&db)?.unwrap();
    let original = registry::bindings(&db.conn)?;
    let second = Store::open(&db.root)?;
    let reused = start(&second, &no_exchange)?;
    assert_eq!(reused["state"], "ready");
    assert_eq!(reused["handshakes"], 0);
    assert_eq!(reused["reused"], spec.members.len());
    assert_eq!(team::raw_revision(&second)?, Some(previous));
    assert_eq!(team::operator_id(&second)?, Some(operator));
    assert_eq!(registry::bindings(&second.conn)?, original);
    assert_eq!(original.len(), spec.members.len());
    for (member, binding) in spec.members.iter().zip(original) {
        assert_eq!(&binding.member, member);
        assert!(binding.active);
        assert_eq!(
            second.resolve(&format!("@{}", member.role), operator)?,
            binding.peer
        );
        assert_eq!(team::lookup(&second, &member.title)?, binding.peer);
        assert!(second.resolve(&member.role, binding.peer).is_err());
    }
    Ok(())
}

#[test]
fn partial_failure_keeps_verified_checkpoint_but_no_public_roster() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    assert!(
        start(&db, &|root, host, prior, prompt, timeout| {
            if host == Host::AgyCli {
                bail!("simulated transport failure")
            }
            ready(root, host, prior, prompt, timeout)
        })
        .is_err()
    );
    assert_eq!(team::status(&db)?["state"], "failed");
    assert_eq!(team::raw_revision(&db)?, None);
    assert!(team::lookup(&db, "writer").is_err());
    assert!(registry::bindings(&db.conn)?.is_empty());
    let saved = db.conn.query_row(
        "SELECT peer FROM hiai_team_steps WHERE role='writer' AND phase='verified'",
        [],
        |r| r.get::<_, String>(0),
    )?;
    let pending: Peer = saved.parse()?;
    assert!(team::managed(&db, pending)?);
    assert!(team::checked(&db, pending).is_err());
    let second = Store::open(&db.root)?;
    let retry = start(&second, &|root, host, prior, prompt, timeout| {
        assert_eq!(host, Host::AgyCli);
        assert!(prior.is_none());
        ready(root, host, prior, prompt, timeout)
    })?;
    assert_eq!(retry["created"], 1);
    assert_eq!(retry["reused"], 1);
    assert_eq!(retry["handshakes"], 1);
    assert_eq!(team::lookup(&second, "@writer")?.to_string(), saved);
    assert_eq!(team::lookup(&second, "审查员")?.host, Host::AgyCli);
    Ok(())
}

#[test]
fn malformed_challenges_wrong_harness_and_replaced_session_fail_closed() -> Result<()> {
    for fault in ["role", "nonce", "extra", "harness"] {
        let (_dir, db) = project(Some(PAIR));
        let result = start(&db, &move |root, host, prior, prompt, timeout| {
            let (mut peer, mut reply) = ready(root, host, prior, prompt, timeout)?;
            match fault {
                "role" => {
                    reply = format!(
                        "READY stranger {}",
                        reply.split_whitespace().last().unwrap()
                    )
                }
                "nonce" => reply = format!("{} invalid", reply.rsplit_once(' ').unwrap().0),
                "extra" => reply.push_str("\nextra line"),
                _ => peer.host = Host::Operator,
            }
            Ok((peer, reply))
        });
        assert!(result.is_err(), "{fault}");
        assert!(team::raw_revision(&db)?.is_none());
        assert!(registry::bindings(&db.conn)?.is_empty());
        assert!(db.sessions()?.iter().all(|s| s.source == "operator"));
    }
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let revision = team::raw_revision(&db)?;
    let old = registry::bindings(&db.conn)?;
    assert!(
        team::start_with(
            &db,
            None,
            TIMEOUT,
            true,
            false,
            &|root, host, prior, prompt, timeout| {
                assert!(prior.is_some());
                ready(root, host, None, prompt, timeout)
            }
        )
        .is_err()
    );
    assert_eq!(revision, team::raw_revision(&db)?);
    assert_eq!(old, registry::bindings(&db.conn)?);
    // A rejected session substitution must not become the checkpoint on retry.
    let retried = start(&db, &ready)?;
    assert_eq!(retried["handshakes"], old.len());
    for previous in old {
        assert_eq!(team::lookup(&db, &previous.member.role)?, previous.peer);
    }
    Ok(())
}

#[test]
fn retry_after_bad_nonce_reuses_pending_session_with_new_challenge() -> Result<()> {
    use std::sync::{Arc, Mutex};
    let (_dir, db) = project(Some(PAIR));
    let seen = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&seen);
    let bad = start(&db, &move |root, host, prior, prompt, timeout| {
        let (p, token) = ready(root, host, prior, prompt, timeout)?;
        if host == Host::AgyCli {
            *capture.lock().unwrap() = Some((p, token));
            return Ok((p, "READY review bad".into()));
        }
        Ok((p, token))
    });
    assert!(bad.is_err());
    let (pending, old_token) = seen.lock().unwrap().take().unwrap();
    assert!(team::managed(&db, pending)?);
    assert!(team::checked(&db, pending).is_err());
    assert!(team::lookup(&db, "review").is_err());
    let resumed = start(&db, &move |root, host, prior, prompt, timeout| {
        assert_eq!(host, Host::AgyCli);
        assert_eq!(prior, Some(pending));
        assert_ne!(answer(prompt), old_token);
        ready(root, host, prior, prompt, timeout)
    })?;
    assert_eq!(resumed["handshakes"], 1);
    assert_eq!(team::lookup(&db, "review")?, pending);
    Ok(())
}

#[test]
fn changed_config_failure_keeps_snapshot_and_blocks_old_routes() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let (writer, review) = (team::lookup(&db, "writer")?, team::lookup(&db, "review")?);
    let old = team::raw_revision(&db)?;
    let previous = registry::bindings(&db.conn)?;
    let revised = PAIR.replace("检查初稿", "核查来源");
    team::write_config(&db.root, Some(PAIR), &revised)?;
    assert_eq!(team::status(&db)?["state"], "changed");
    assert!(
        start(&db, &|_, host, prior, _, _| {
            assert_eq!(host, Host::AgyCli);
            assert!(prior.is_none());
            bail!("changed role unavailable")
        })
        .is_err()
    );
    assert_eq!(team::raw_revision(&db)?, old);
    assert_eq!(registry::bindings(&db.conn)?, previous);
    for peer in [writer, review] {
        assert!(team::checked(&db, peer).is_err());
    }
    assert!(team::lookup(&db, "撰稿人").is_err());
    assert!(team::lookup(&db, "@writer").is_err());
    assert!(team::lookup(&db, "审查员").is_err());
    let next = start(&db, &ready)?;
    assert_eq!(next["created"], 1);
    assert_eq!(team::lookup(&db, "writer")?, writer);
    assert_ne!(team::lookup(&db, "review")?, review);
    assert!(team::checked(&db, review).is_err());
    assert_ne!(team::raw_revision(&db)?, old);
    Ok(())
}

#[test]
fn removing_a_member_or_manifest_never_retargets_an_old_address() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let writer = team::lookup(&db, "writer")?;
    let review = team::lookup(&db, "review")?;
    let reduced = PAIR.rsplit_once("[[members]]").unwrap().0;
    team::write_config(&db.root, Some(PAIR), reduced)?;
    let started = start(&db, &no_exchange)?;
    assert_eq!(started["reused"], 1);
    assert_eq!(team::lookup(&db, "writer")?, writer);
    assert!(team::lookup(&db, "review").is_err());
    assert!(team::checked(&db, review).is_err());
    fs::remove_file(db.root.join("team.toml"))?;
    assert!(team::lookup(&db, "writer").is_err());
    assert!(team::checked(&db, writer).is_err());
    assert!(start(&db, &no_exchange).is_err());
    Ok(())
}

#[test]
fn down_then_up_reverifies_and_fresh_allocates_new_sessions() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let old = registry::bindings(&db.conn)?;
    assert_eq!(team::stop(&db)?["count"], 2);
    assert_eq!(team::stop(&db)?["count"], 0);
    assert_eq!(team::status(&db)?["state"], "stopped");
    assert!(team::lookup(&db, "writer").is_err());
    assert!(team::checked(&db, old[0].peer).is_err());
    let started = start(&db, &|root, host, prior, prompt, timeout| {
        assert!(prior.is_some());
        ready(root, host, prior, prompt, timeout)
    })?;
    assert_eq!(started["reused"], 2);
    assert_eq!(started["handshakes"], 2);
    for b in &old {
        assert_eq!(team::lookup(&db, &b.member.role)?, b.peer);
    }
    let fresh = team::start_with(
        &db,
        None,
        TIMEOUT,
        false,
        true,
        &|root, host, prior, prompt, timeout| {
            assert!(prior.is_none());
            ready(root, host, prior, prompt, timeout)
        },
    )?;
    assert_eq!(fresh["created"], 2);
    for b in old {
        assert!(team::checked(&db, b.peer).is_err());
    }
    Ok(())
}

#[test]
fn conflicting_start_stop_and_delivery_locks_are_rejected() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    let other = Store::open(&db.root)?;
    let job = team::gate(&db.root, false)?;
    assert!(start(&other, &no_exchange).is_err());
    assert!(team::stop(&other).is_err());
    assert!(team::gate(&other.root, false).is_ok());
    drop(job);
    start(&db, &|root, host, prior, prompt, timeout| {
        let competing = Store::open(root)?;
        assert!(team::gate(root, false).is_err());
        assert!(start(&competing, &no_exchange).is_err());
        assert!(team::stop(&competing).is_err());
        ready(root, host, prior, prompt, timeout)
    })?;
    assert!(team::gate(&other.root, true).is_ok());
    Ok(())
}

#[test]
fn edit_during_handshake_prevents_publish() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    let error = start(&db, &|root, host, prior, prompt, timeout| {
        if host == Host::AgyCli {
            fs::write(root.join("team.toml"), PAIR.replace("检查初稿", "新工作"))?;
        }
        ready(root, host, prior, prompt, timeout)
    })
    .unwrap_err();
    assert!(error.to_string().contains("配置"), "{error}");
    assert!(team::raw_revision(&db)?.is_none());
    assert!(registry::bindings(&db.conn)?.is_empty());
    assert!(team::lookup(&db, "writer").is_err());
    Ok(())
}

#[test]
fn replacing_one_member_preserves_other_id_and_rejects_old_route() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    start(&db, &ready)?;
    let writer = team::lookup(&db, "@writer")?;
    let reviewer = team::lookup(&db, "审查员")?;
    let result = team::start_impl(
        &db,
        None,
        TIMEOUT,
        false,
        false,
        Some("撰稿人"),
        Some(&ready),
    )?;
    assert_eq!(result["handshakes"], 1);
    assert_ne!(team::lookup(&db, "writer")?, writer);
    assert_eq!(team::lookup(&db, "review")?, reviewer);
    assert!(team::checked(&db, writer).is_err());
    assert!(
        team::start_impl(
            &db,
            None,
            TIMEOUT,
            false,
            false,
            Some("missing"),
            Some(&no_exchange)
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn only_a_keyed_managed_request_with_no_job_or_usage_can_finish_admission() -> Result<()> {
    use crate::{
        intent::Kind,
        store::{Outgoing, now},
    };
    let (_dir, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let to = team::lookup(&db, "review")?;
    let from = team::operator_id(&db)?.unwrap();
    let (_manifest, rev) = team::require_active(&db)?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET published_ms=?",
        [now() - 1000],
    )?;
    let create = |db: &mut Store, key: Option<&str>| -> Result<_> {
        Ok(db
            .record_classified(
                Outgoing {
                    from,
                    to,
                    body: "resumable only before scheduling",
                    parent: None,
                    request_key: key,
                    wait: Duration::ZERO,
                    lease: None,
                    resume: None,
                },
                Kind::Question,
                false,
            )?
            .0)
    };
    let keyed = create(&mut db, Some("keyed"))?;
    let other = create(&mut db, Some("other"))?;
    let unkeyed = create(&mut db, None)?;
    assert!(crate::delivery::unsubmitted(&db, &keyed, to)?);
    assert!(!crate::delivery::unsubmitted(&db, &unkeyed, to)?);
    db.conn.execute(
        "INSERT INTO hiai_team_jobs VALUES(?,?,'failed',NULL,1)",
        rusqlite::params![keyed.id, rev],
    )?;
    assert!(!crate::delivery::unsubmitted(&db, &keyed, to)?);
    crate::stats::track(
        &db,
        "review",
        to.host,
        crate::stats::Purpose::Message(&other.id),
        || Ok(()),
    )?;
    assert!(!crate::delivery::unsubmitted(&db, &other, to)?);
    let stale = create(&mut db, Some("stale"))?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET published_ms=?",
        [now() + 1000],
    )?;
    assert!(!crate::delivery::unsubmitted(&db, &stale, to)?);
    Ok(())
}

#[test]
fn silent_notices_bypass_a_busy_model_but_never_bypass_retired_roles() -> Result<()> {
    use crate::intent::Kind;
    let (_dir, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let me = team::operator_id(&db)?.unwrap();
    let to = team::lookup(&db, "review")?;
    let before = crate::stats::report(&db, None)?;
    assert_eq!(before["totals"]["requests"], 2);
    assert_eq!(before["totals"]["by_purpose"]["handshake"], 2);
    let held = crate::delivery::admit(&db, to, false)?;
    let submit = |db: &mut Store, kind: Kind| {
        crate::mailbox::send(
            db,
            me,
            to,
            crate::mailbox::Text {
                text: "short local note".into(),
                key: Some(kind.as_str().into()),
                kind: Some(kind),
                ..Default::default()
            },
            None,
            0,
            None,
        )
    };
    for kind in [Kind::Info, Kind::Progress, Kind::Ack, Kind::Result] {
        let sent = submit(&mut db, kind)?;
        assert_eq!(sent["route"], "silent");
        assert_eq!(sent["kind"], kind.as_str());
        assert_eq!(sent["silent"], true);
        assert_eq!(submit(&mut db, kind)?["duplicate"], true);
    }
    assert!(submit(&mut db, Kind::Task).is_err());
    assert!(db.inbox(to, false)?.is_empty());
    assert_eq!(db.silent_inbox(to, true)?.len(), 4);
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM hiai_team_jobs", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    drop(held);
    let after = crate::stats::report(&db, None)?;
    assert_eq!(after["totals"]["requests"], before["totals"]["requests"]);
    assert_eq!(after["totals"]["silent"], 4);
    assert_eq!(after["totals"]["native_notifications"], 0);
    assert!(after["totals"]["model_calls"].is_null());
    let review = after["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["role"] == "review")
        .unwrap();
    assert_eq!(review["messages"], 4);
    assert_eq!(review["requests"], 1);
    assert_eq!(start(&db, &no_exchange)?["handshakes"], 0);
    assert_eq!(crate::stats::report(&db, None)?["totals"]["requests"], 2);
    team::stop(&db)?;
    assert!(submit(&mut db, Kind::Info).is_err());
    Ok(())
}

#[test]
fn busy_and_no_push_fail_before_inserting_a_message() -> Result<()> {
    let (_dir, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let me = team::operator_id(&db)?.unwrap();
    let to = team::lookup(&db, "review")?;
    let text = |no_push| crate::mailbox::Text {
        text: "test".into(),
        key: None,
        no_push,
        ..Default::default()
    };
    assert!(crate::mailbox::send(&mut db, me, to, text(true), None, 0, None).is_err());
    let lock = crate::delivery::admit(&db, to, false)?.unwrap();
    assert!(crate::mailbox::send(&mut db, me, to, text(false), None, 15, None).is_err());
    assert!(db.inbox(to, true)?.is_empty());
    assert!(team::stop(&db).is_err());
    drop(lock);
    let (m, _) = db.record(crate::store::Outgoing {
        from: me,
        to,
        body: "queued",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    let rev = team::require_active(&db)?.1;
    db.conn.execute(
        "INSERT INTO hiai_team_jobs VALUES(?,?,'queued',NULL,1)",
        rusqlite::params![m.id, rev],
    )?;
    assert!(crate::delivery::admit(&db, to, false).is_err());
    assert!(crate::delivery::admit(&db, team::lookup(&db, "writer")?, false)?.is_some());
    Ok(())
}

#[test]
fn duties_update_native_and_managed_without_replacing_history_or_checkpoints() -> Result<()> {
    use crate::native_roles;
    let (_dir, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let retired = team::lookup(&db, "writer")?;
    let review = team::lookup(&db, "review")?;
    let writer = native(&db, Host::Codex, "hook")?;
    native_roles::change(&mut db, "writer", Some(writer), None)?;
    let (history, _) = db.record(crate::store::Outgoing {
        from: writer,
        to: review,
        body: "保留原文和未读状态",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    let old = team::require_active(&db)?.1;
    let inactive = registry::by_peer(&db.conn, retired)?.unwrap();
    assert!(!inactive.active);
    let mut active = registry::by_peer(&db.conn, review)?.unwrap();
    db.register(review, "ended", "hook")?;
    let pin = native_roles::pins(&db.conn)?.remove(0);
    let sessions = serde_json::to_value(db.sessions()?)?;
    let archive = serde_json::to_value(db.inbox(review, true)?)?;
    assert_eq!(db.get(review, &history.id)?.read_ms, None);
    let update = PAIR
        .replace("写初稿", "负责 UX 设计和开发")
        .replace("检查初稿", "审查交付质量");
    let spec = team::write_config(&db.root, Some(PAIR), &update)?;
    assert!(team::require_active(&db).is_err());
    let result = team::apply_duties(&db)?;
    assert_eq!(result["roles"], serde_json::json!(["writer", "review"]));
    assert_eq!(result["updated"], 2);
    assert_eq!(result["created"], 0);
    assert_eq!(result["handshakes"], 0);
    assert_ne!(result["revision"], old);
    assert_eq!(team::require_active(&db)?.0, spec);
    assert_eq!(team::lookup(&db, "writer")?, writer);
    assert_eq!(team::lookup(&db, "review")?, review);
    assert_eq!(registry::by_peer(&db.conn, retired)?, Some(inactive));
    active.member = spec.members[1].clone();
    assert_eq!(registry::by_peer(&db.conn, review)?, Some(active));
    let after = native_roles::pins(&db.conn)?.remove(0);
    assert_eq!(
        (after.peer, after.bound, after.fallback, after.token),
        (pin.peer, pin.bound, pin.fallback, pin.token)
    );
    assert_eq!(serde_json::to_value(db.sessions()?)?, sessions);
    assert_eq!(serde_json::to_value(db.inbox(review, true)?)?, archive);
    // The repeat validates the updated signature and timestamps again.
    let repeated = team::apply_duties(&db)?;
    assert_eq!(repeated["changed"], false);
    assert_eq!(repeated["revision"], result["revision"]);
    assert_eq!(start(&db, &no_exchange)?["handshakes"], 0);
    team::start_with(
        &db,
        None,
        TIMEOUT,
        true,
        false,
        &move |path, host, prior, prompt, timeout| {
            assert_eq!(prior, Some(review));
            assert!(prompt.contains("审查交付质量"));
            ready(path, host, prior, prompt, timeout)
        },
    )?;
    Ok(())
}

#[test]
fn duties_reject_structural_edits_unpublished_and_stopped_teams() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    assert!(team::apply_duties(&db).is_err());
    start(&db, &ready)?;
    let before = team::raw_revision(&db)?;
    let active = registry::bindings(&db.conn)?;
    let (head, members) = PAIR.split_once("[[members]]").unwrap();
    let (writer, review) = members.split_once("[[members]]").unwrap();
    for text in [
        PAIR.replace("编审组", "新团队"),
        PAIR.replace("writer", "author"),
        PAIR.replace("撰稿人", "作者"),
        PAIR.replace("codex", "agy"),
        PAIR.replacen("harness=", "mode=\"existing\"\nharness=", 1),
        format!("{head}[[members]]{review}[[members]]{writer}"),
        format!("{head}[[members]]{writer}"),
    ] {
        let text = text.replace("写初稿", "新职责");
        registry::parse(&text)?;
        fs::write(db.root.join("team.toml"), &text)?;
        assert!(team::apply_duties(&db).is_err(), "{text}");
        assert_eq!(team::raw_revision(&db)?, before);
        assert_eq!(registry::bindings(&db.conn)?, active);
    }
    fs::write(db.root.join("team.toml"), PAIR.replace("写初稿", "新职责"))?;
    team::stop(&db)?;
    assert!(team::apply_duties(&db).is_err());
    assert!(team::raw_revision(&db)?.is_none());
    Ok(())
}

#[test]
fn duties_refuse_wrong_root_incomplete_roster_and_unverified_members() -> Result<()> {
    for corruption in [
        "UPDATE hiai_team_runtime SET root='another-root'",
        "UPDATE hiai_team_bindings SET active=0 WHERE role='writer'",
        "UPDATE hiai_team_bindings SET slot=7 WHERE role='writer'",
        "UPDATE hiai_team_owned SET role='other' WHERE role='writer'",
        "UPDATE hiai_team_steps SET signature='unrelated' WHERE role='writer'",
        "UPDATE hiai_team_steps SET phase='failed' WHERE role='writer'",
        "UPDATE hiai_team_steps SET verified_ms=verified_ms+1 WHERE role='writer'",
        "UPDATE hiai_team_steps SET peer=(SELECT peer FROM hiai_team_steps WHERE role='review') WHERE role='writer'",
    ] {
        let (_dir, db) = project(Some(PAIR));
        start(&db, &ready)?;
        team::write_config(
            &db.root,
            Some(PAIR),
            &PAIR.replace("检查初稿", "仅改第二位"),
        )?;
        assert_eq!(db.conn.execute(corruption, [])?, 1);
        let active = registry::bindings(&db.conn)?;
        assert!(team::apply_duties(&db).is_err(), "{corruption}");
        assert_eq!(registry::bindings(&db.conn)?, active);
    }
    let (_dir, mut db) = project(Some(PAIR));
    let writer = native(&db, Host::Codex, "hook")?;
    let review = native(&db, Host::Agy, "cli")?;
    crate::native_roles::change(&mut db, "writer", Some(writer), None)?;
    crate::native_roles::change(&mut db, "review", Some(review), None)?;
    start(&db, &no_exchange)?;
    team::write_config(&db.root, Some(PAIR), &PAIR.replace("写初稿", "新职责"))?;
    db.register(review, "ended", "cli")?;
    assert!(team::apply_duties(&db).is_err());
    db.register(review, "active", "cli")?;
    assert_eq!(team::apply_duties(&db)?["updated"], 1);
    assert_eq!(team::lookup(&db, "review")?, review);
    Ok(())
}

#[test]
fn duties_block_pending_work_and_roll_back_all_changes_on_commit_failure() -> Result<()> {
    let (_dir, mut db) = project(Some(PAIR));
    start(&db, &ready)?;
    let before = team::raw_revision(&db)?;
    let bindings = registry::bindings(&db.conn)?;
    let (pending, _) = db.record(crate::store::Outgoing {
        from: team::operator_id(&db)?.unwrap(),
        to: team::lookup(&db, "review")?,
        body: "处理中",
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    team::write_config(&db.root, Some(PAIR), &PAIR.replace("初稿", "终稿"))?;
    let gate = team::gate(&db.root, false)?;
    assert!(team::apply_duties(&db).is_err());
    drop(gate);
    db.conn.execute(
        "INSERT INTO hiai_team_jobs VALUES(?,?,'queued',NULL,1)",
        rusqlite::params![pending.id, before.as_ref().unwrap().0],
    )?;
    assert!(team::apply_duties(&db).is_err());
    db.conn
        .execute("UPDATE hiai_team_jobs SET phase='running'", [])?;
    assert!(team::apply_duties(&db).is_err());
    db.conn
        .execute("UPDATE hiai_team_jobs SET phase='done'", [])?;
    db.conn.execute(
        "INSERT INTO hiai_desktop_requests VALUES('writer','codex','nonce',NULL,'sending',1)",
        [],
    )?;
    assert!(team::apply_duties(&db).is_err());
    db.conn.execute("DELETE FROM hiai_desktop_requests", [])?;
    db.conn.execute_batch(
        "CREATE TEMP TRIGGER refuse_duties BEFORE UPDATE OF revision ON hiai_team_runtime
        BEGIN SELECT RAISE(ABORT,'test refusal'); END;",
    )?;
    let error = team::apply_duties(&db).unwrap_err();
    assert!(error.to_string().contains("test refusal"));
    assert_eq!(team::raw_revision(&db)?, before);
    assert_eq!(registry::bindings(&db.conn)?, bindings);
    db.conn.execute_batch("DROP TRIGGER refuse_duties")?;
    // A partially committed signature would make the retry fail validation.
    assert_eq!(team::apply_duties(&db)?["updated"], 2);
    assert_eq!(start(&db, &no_exchange)?["created"], 0);
    Ok(())
}

#[test]
fn edited_manifest_does_not_overwrite_a_newer_file() -> Result<()> {
    let (_dir, db) = project(Some(PAIR));
    let stale = PAIR.to_string();
    let changed = PAIR.replace("编审组", "发布团队");
    team::write_config(&db.root, Some(&stale), &changed)?;
    assert!(team::write_config(&db.root, Some(&stale), PAIR).is_err());
    assert_eq!(team::config(&db.root)?.unwrap(), changed);
    Ok(())
}
