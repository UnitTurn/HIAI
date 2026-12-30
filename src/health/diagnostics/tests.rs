use super::super::escalation_io::fixture::{isolated, project};
use super::*;

#[test]
fn remaining_eleven_preserve_unread_and_classify_offline_and_replied_unknown() -> Result<()> {
    isolated(
        "health::diagnostics::tests::remaining_eleven_preserve_unread_and_classify_offline_and_replied_unknown",
        |profile, root| {
            let (db, ops, dest) = project(profile, &root.join("fixture"), "lead")?;
            let op = team::operator_id(&db)?.unwrap();
            let retired = Peer {
                host: Host::Codex,
                id: Uuid::new_v4(),
            };
            db.register(retired, "ended", "hook")?;
            let lead = super::super::escalation_io::recipient(profile, &ops)?;
            db.conn.execute_batch(
            "CREATE TABLE hiai_task_notices(message_id TEXT PRIMARY KEY,dest TEXT,phase TEXT,binding TEXT,grant_id TEXT,role TEXT);
             CREATE TABLE hiai_direct_targets(message_id TEXT PRIMARY KEY,recipient TEXT,binding TEXT,grant_id TEXT);")?;
            let mut backlog = Vec::new();
            let mut delivery = Vec::new();
            let mut original = String::new();
            let cases = [
                ("hook_signal", ""),
                ("hook_signal", ""),
                ("hook_signal", ""),
                ("codex_queued", ""),
                ("hook_signal", "coord"),
                ("codex_queued", "coord"),
                ("codex_queued", "coord"),
                ("hook_signal", "discuss"),
                ("hook_pending", "reply"),
                ("hook_notice", "task"),
                ("hook_notice", "task"),
                ("stored_offline", ""),
                ("delivery_unknown", ""),
            ];
            let at = now() - HOUR - 500;
            for (i, (route, group)) in cases.into_iter().enumerate() {
                let peer = if (8..=11).contains(&i) { retired } else { dest };
                let id = Uuid::new_v4().to_string();
                let parent = if group == "reply" {
                    let prior = Uuid::new_v4().to_string();
                    db.conn.execute("INSERT INTO messages(id,sender,dest,body,created,read_at) VALUES(?,?,?,'original',?,?)",
                        params![prior,peer.to_string(),op.to_string(),at-2,at-1])?;
                    Some(prior)
                } else {
                    None
                };
                let key = format!("hiai-{group}-{id}");
                db.conn.execute("INSERT INTO messages(id,sender,dest,body,parent,request_key,created,route,notice_at) VALUES(?,?,?,'sensitive-fixture',?,?,?,?,?)",
                params![id,op.to_string(),peer.to_string(),parent,key,at,route,at])?;
                let seq = db.conn.last_insert_rowid();
                db.conn.execute(
                    "INSERT INTO hiai_message_kinds VALUES(?,'task',0,'lead')",
                    [&id],
                )?;
                db.conn.execute(
                    "INSERT INTO hiai_direct_targets VALUES(?,'lead',?,?)",
                    params![id, lead.binding, lead.project],
                )?;
                if i == 0 {
                    original = id.clone();
                }
                if matches!(group, "coord" | "discuss" | "task") {
                    let phase = if group == "task" {
                        "done".to_owned()
                    } else {
                        format!("{group}_done")
                    };
                    db.conn.execute(
                        "INSERT INTO hiai_task_notices VALUES(?,?,?,?,?,'lead')",
                        params![id, peer.to_string(), phase, lead.binding, lead.project],
                    )?;
                }
                if i < 11 {
                    backlog.push(seq)
                } else if i == 11 {
                    delivery.push(seq)
                } else {
                    db.conn.execute(
                        "UPDATE messages SET read_at=? WHERE id=?",
                        params![at + 1, id],
                    )?;
                    db.conn.execute("INSERT INTO messages(id,sender,dest,body,parent,created,route,read_at) VALUES(?,?,?,'sensitive-answer',?,?,'reply_signal',?)",
                    params![Uuid::new_v4().to_string(),peer.to_string(),op.to_string(),id,at+2,at+3])?;
                    let signed = breakdown(&db, &[], &[seq])?;
                    assert_eq!(signed["delivery"]["routes"]["delivery_unknown"], 1);
                    assert_eq!(signed["delivery"]["receipts"]["replied"], 1);
                }
            }
            let reader = Store::inspect(&db.root)?;
            let tx = reader.conn.unchecked_transaction()?;
            let data = breakdown(&reader, &backlog, &delivery)?;
            tx.commit()?;
            let scan = scan::collect(profile, at - 5, now(), None, None, Mode::Standard)?;
            assert_eq!(scan.diagnostics, vec![data.clone()]);
            assert_eq!(sanitize(&data), Some(data.clone()));
            assert_eq!(scan.unread, 12);
            let b = &data["backlog"];
            assert_eq!(b["total"], 11);
            assert_eq!(
                b["routes"],
                json!({"hook_signal":5,"codex_queued":3,"hook_notice":2,"hook_pending":1})
            );
            assert_eq!(
                b["kind"],
                json!({"ordinary":4,"task":2,"coordination":3,"discussion":1,"reply":1,"unknown":0})
            );
            assert_eq!(
                b["binding"],
                json!({"current":8,"historical":3,"unverified":0})
            );
            assert_eq!(b["receipts"]["unread"], 11);
            assert_eq!(data["delivery"]["routes"], json!({"stored_offline":1}));
            assert_eq!(data["delivery"]["binding"]["historical"], 1);
            for secret in [
                "sensitive-fixture",
                "sensitive-answer",
                &lead.binding,
                &lead.address,
                &lead.project,
                &original,
            ] {
                assert!(!data.to_string().contains(secret));
            }
            assert_eq!(
                db.conn.query_row(
                    "SELECT count(*) FROM messages WHERE read_at IS NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                12
            );
            db.conn.execute(
                "UPDATE hiai_native_roles SET token=? WHERE role='lead'",
                [Uuid::new_v4().to_string()],
            )?;
            let retired = breakdown(&reader, &backlog, &delivery)?;
            assert_eq!(retired["backlog"]["binding"]["historical"], 11);
            assert_eq!(retired["backlog"]["total"], 11);
            Ok(())
        },
    )
}

#[test]
fn persisted_diagnostics_accept_only_consistent_bounded_counts() {
    let good = json!({"backlog":empty(),"delivery":empty()});
    assert_eq!(sanitize(&good), Some(good.clone()));
    for bad in [
        json!(-1),
        json!(1.25),
        json!("private"),
        json!(true),
        json!(u64::MAX),
    ] {
        let mut record = good.clone();
        record["delivery"]["total"] = bad;
        assert!(sanitize(&record).is_none());
    }
    for label in ["binding", "routes", "receipts", "kind"] {
        let mut record = good.clone();
        record["delivery"][label]["private-field"] = json!(0);
        assert!(sanitize(&record).is_none());
    }
    let mut extra = good.clone();
    extra["backlog"]["detail"] = json!("private-value");
    assert!(sanitize(&extra).is_none());
    let mut mismatch = good.clone();
    mismatch["delivery"]["routes"]["delivery_unknown"] = json!(1);
    assert!(sanitize(&mismatch).is_none());
}

#[test]
fn old_mailbox_and_invalid_route_do_not_leak_or_migrate() -> Result<()> {
    isolated(
        "health::diagnostics::tests::old_mailbox_and_invalid_route_do_not_leak_or_migrate",
        |_, root| {
            let db = Store::open(root)?;
            let a = Peer {
                host: Host::Codex,
                id: Uuid::new_v4(),
            };
            let b = Peer {
                host: Host::Codex,
                id: Uuid::new_v4(),
            };
            db.register(a, "active", "hook")?;
            db.register(b, "active", "hook")?;
            db.conn.execute("INSERT INTO messages(id,sender,dest,body,created,route) VALUES(?,?,?,'hidden',1,'opaque-unknown')",
            params![Uuid::new_v4().to_string(),a.to_string(),b.to_string()])?;
            let seq = db.conn.last_insert_rowid();
            let data = breakdown(&Store::inspect(&db.root)?, &[seq, seq], &[])?;
            assert_eq!(data["backlog"]["total"], 1);
            assert_eq!(data["backlog"]["routes"], json!({"unknown":1}));
            assert!(!data.to_string().contains("opaque"));
            assert!(!installed(&db, "hiai_direct_targets")?);
            assert!(!installed(&db, "hiai_native_roles")?);
            Ok(())
        },
    )
}
