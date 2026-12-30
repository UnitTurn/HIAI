use super::*;
use crate::cli::{Action, Cli};
use clap::Parser;

#[test]
fn all_business_channels_share_warning_and_redaction_policy() {
    for channel in [
        notices::Channel::Task,
        notices::Channel::Discussion,
        notices::Channel::Coordination,
    ] {
        for (status, warning) in [
            ("hook_notice", None),
            ("agentapi_accepted", None),
            ("read", None),
            ("retry_pending", None),
            ("delivery_unknown", Some("不会自动重投")),
            ("push_failed", Some("投递失败")),
            ("wake_attention", Some("暂未唤醒")),
            ("untrusted-code", Some("状态暂不可用")),
        ] {
            let mut view = json!({"committed":true});
            channel.publish(
                &mut view,
                vec![json!({"status":status,"role":"member","task_id":"unrelated-id"})],
                false,
            );
            assert_eq!(view["committed"], true);
            assert_eq!(
                view["notifications"][0]["status"],
                crate::delivery::status::code(status)
            );
            assert!(!view.to_string().contains("untrusted-code"));
            if channel != notices::Channel::Task {
                assert!(!view.to_string().contains("unrelated-id"))
            }
            if let Some(msg) = warning {
                assert!(view["notification_warning"].as_str().unwrap().contains(msg));
            } else {
                assert!(view.get("notification_warning").is_none());
            }
        }
    }
}

#[test]
fn notification_warning_keeps_the_committed_task_and_uncertain_receipt_distinct() {
    let task = json!({"state":"working","version":3});
    let mut result = json!({"task":task,"duplicate":false});
    let notices = vec![
        json!({"status":"codex_queued","role":"first"}),
        json!({"status":"delivery_unknown","role":"private-role","task_id":"private-id"}),
    ];
    notices::Channel::Task.publish(&mut result, notices.clone(), false);
    assert_eq!(result["task"], task);
    assert_eq!(result["duplicate"], false);
    assert_eq!(result["notifications"], Value::Array(notices));
    let message = result["notification_warning"].as_str().unwrap();
    for text in [
        "已提交",
        "送达未确认",
        "不会自动重投",
        "请勿重复提交",
        "hiai daemon status",
        "hiai task mine",
        "hiai task show <ID>",
    ] {
        assert!(message.contains(text), "{text}");
    }
    assert!(!message.contains("private-") && !message.contains("投递失败"));
}

#[test]
fn notification_warning_distinguishes_failure_mixed_results_and_ordinary_waits() {
    let report = |statuses: &[&str], incomplete| {
        let mut result = json!({});
        let notices = statuses
            .iter()
            .map(|status| json!({"status":status}))
            .collect();
        notices::Channel::Task.publish(&mut result, notices, incomplete);
        result
    };
    for status in ["push_failed", "team_failed"] {
        let result = report(&[status], false);
        let warning = result["notification_warning"].as_str().unwrap();
        assert!(warning.contains("投递失败") && !warning.contains("送达未确认"));
    }
    let mixed = report(&["push_failed", "delivery_unknown"], true);
    let warning = mixed["notification_warning"].as_str().unwrap();
    assert!(warning.contains("投递失败") && warning.contains("送达未确认"));
    assert_eq!(mixed, report(&["push_failed", "delivery_unknown"], false));
    assert!(
        report(&["wake_deferred"], false)["notification_warning"]
            .as_str()
            .unwrap()
            .contains("暂未唤醒")
    );
    assert!(report(&[], true)["notification_warning"].is_string());
    for statuses in [
        &[][..],
        &["read", "codex_queued", "agentapi_accepted"],
        &["pending", "hook_pending", "retry_pending", "wake_pending"],
    ] {
        assert!(
            report(statuses, false)
                .get("notification_warning")
                .is_none()
        );
    }
}

fn shortcut(args: &[&str]) -> Result<Value> {
    let cli = Cli::try_parse_from(["hiai", "task"].into_iter().chain(args.iter().copied()))?;
    let Action::Task { command } = cli.cmd else {
        unreachable!()
    };
    command.request(|_| {
        Ok(br#"[{"ref":"a","to":"@worker","title":"item","criteria":"done"}]"#.to_vec())
    })
}

#[test]
fn shortcuts_preserve_one_strict_task_object() -> Result<()> {
    let id = Uuid::new_v4().to_string();
    let plan = shortcut(&["plan", &id, "-", "--version", "3", "--key", "p"])?;
    assert_eq!(plan["op"], "plan");
    assert_eq!(plan["steps"][0]["to"], "@worker");
    assert_eq!(plan["version"], 3);
    let handoff = shortcut(&[
        "handoff",
        &id,
        "@review",
        "--reason",
        "next",
        "-v",
        "3",
        "-k",
        "h",
        "--ttl-seconds",
        "90",
    ])?;
    assert_eq!(
        handoff,
        json!({"op":"handoff","id":id,"to":"@review","version":3,"key":"h","reason":"next","ttl_seconds":90})
    );
    for op in ["start", "accept", "withdraw", "approve"] {
        let req = shortcut(&[op, &id, "-v", "1", "-k", "stable"])?;
        assert_eq!(req, json!({"op":op,"id":id,"version":1,"key":"stable"}));
    }
    for bad in [
        r#"{"op":"list","op":"mine"}"#,
        r#"{"op":"plan","steps":[{"to":"@a","to":"@b"}]}"#,
        r#"{"op":"show"}{}"#,
        r#"{"op":"start","version":1.25}"#,
        r#"[]"#,
    ] {
        assert!(shortcut(&["apply", bad]).is_err());
    }
    assert!(shortcut(&["start", &id, "--key", "no-version"]).is_err());
    assert!(shortcut(&["approve", &id, "--version", "3"]).is_err());
    Ok(())
}

#[test]
fn notice_is_atomic_idempotent_and_bound_to_a_generation() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let grant = Uuid::new_v4().to_string();
    let task = Uuid::new_v4().to_string();
    let pin = Uuid::new_v4().to_string();
    let to = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    let stage = |db: &Connection, token: &str| enqueue(db, &grant, &task, 1, "left", to, token);
    assert!(stage(&db, &pin).is_err());
    {
        let tx = db.transaction()?;
        stage(&tx, &pin)?;
        tx.rollback()?;
    }
    assert!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_task_notices')",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    let tx = db.transaction()?;
    let notice = stage(&tx, &pin)?;
    assert_eq!(notice, stage(&tx, &pin)?);
    assert!(stage(&tx, &Uuid::new_v4().to_string()).is_err());
    assert!(
        enqueue(
            &tx,
            &grant,
            &task,
            2,
            "invalid",
            Peer {
                host: Host::AgyCli,
                ..to
            },
            &pin
        )
        .is_err()
    );
    tx.commit()?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM hiai_task_notices", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

// Keep the two post-commit admissions synchronized so this race does not
// depend on which CLI won the task writer lock. The existing queue double
// appends the actual notice ID, never merely the result of the SQL insert.
#[test]
fn parallel_submissions_wait_before_spawn_and_queue_both_notices_once() -> Result<()> {
    use crate::{global, store::Store, tasks, team};
    use std::{
        env, fs,
        process::Command,
        sync::Barrier,
        thread,
        time::{Duration, Instant},
    };
    const CHILD: &str = "HIAI_TEST_PARALLEL_TASK_NOTICES";
    const NAME: &str =
        "task_io::tests::parallel_submissions_wait_before_spawn_and_queue_both_notices_once";
    if env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir()?;
        let root = home.path().join("project");
        fs::create_dir(&root)?;
        let stub = home.path().join("codex.exe");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/notify.rs");
        ensure!(
            Command::new("rustc")
                .arg("--edition=2024")
                .arg(fixture)
                .arg("-o")
                .arg(&stub)
                .status()?
                .success(),
            "queue fixture failed"
        );
        let mut cmd = Command::new(env::current_exe()?);
        cmd.env_clear().current_dir(root);
        for key in ["SystemRoot", "SystemDrive", "WINDIR", "LANG"] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "TMPDIR",
            "APPDATA",
            "LOCALAPPDATA",
            "PATH",
        ] {
            cmd.env(key, home.path());
        }
        let output = cmd
            .env(CHILD, "1")
            .env("CODEX_HOME", home.path().join("codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH", stub)
            .args(["--exact", NAME, "--nocapture"])
            .output()?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let root = env::current_dir()?;
    let home = root.parent().context("missing fixture profile")?;
    ensure!(
        root.ends_with("project")
            && home.canonicalize()?
                == Path::new(&env::var_os("USERPROFILE").unwrap()).canonicalize()?
            && home.join("codex.exe").canonicalize()?
                == Path::new(&env::var_os("CODEX_APP_RUNTIME_CLI_PATH").unwrap()).canonicalize()?,
        "expected a synthetic project and queue"
    );
    let db = Store::open(&root)?;
    let project = db.root.clone();
    let profile = global::Profile::discover()?;
    profile.enroll_project(&db.root)?;
    let grant = profile.registered_id(&db.root).unwrap();
    team::bootstrap(&db)?;
    let [owner, left, right] = std::array::from_fn(|_| Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    });
    let mut config = "version=1\n[team]\nname='test'\n".to_owned();
    for (role, peer) in [("owner", owner), ("left", left), ("right", right)] {
        config.push_str(&format!(
            "[[members]]\nrole='{role}'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n"
        ));
        db.register(peer, "idle", "hook")?;
        db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
            params![role,peer.to_string(),Uuid::new_v4().to_string()])?;
    }
    let spec = team::write_config(&db.root, None, &config)?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
        params![Uuid::new_v4().to_string(), serde_json::to_string(&spec)?],
    )?;
    let log = home.join("notice-count.txt");
    for label in ["absent", "old"] {
        let _worker = if label == "old" {
            let dir = profile.user_files().join("daemon");
            fs::create_dir_all(&dir)?;
            let f = fs::File::create(dir.join("worker.lock"))?;
            f.try_lock()?;
            let generation = Uuid::new_v4();
            fs::write(
                dir.join("intent.json"),
                json!({"generation":generation,"wanted":true}).to_string(),
            )?;
            fs::write(
                dir.join("report.json"),
                json!({"generation":generation,"version":"0.8.5",
                "supervisor":1,"worker":2,"since_ms":1,"restarts":0,"failed":false})
                .to_string(),
            )?;
            Some(f)
        } else {
            None
        };
        assert_eq!(crate::daemon::running(), label == "old");
        assert!(!crate::daemon::handles_tasks());
        let root_task = tasks::run(
            &root,
            None,
            json!({"op":"create","title":"fixture","to":"@owner",
            "criteria":"done","key":format!("{label}-root")}),
        )?;
        let parent = &root_task["task"]["id"];
        tasks::run(
            &root,
            Some(owner),
            json!({"op":"start","id":parent,"version":1,"key":format!("{label}-start")}),
        )?;
        let plan = tasks::run(
            &root,
            Some(owner),
            json!({"op":"plan","id":parent,"version":2,
            "key":format!("{label}-plan"),"steps":[
                {"ref":"a","title":"a","to":"@left","criteria":"done"},
                {"ref":"b","title":"b","to":"@right","criteria":"done"}]}),
        )?;
        let submit = |who: Peer, role: &str| -> Result<(Value, Value)> {
            let task = plan["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["owner"] == role)
                .unwrap();
            let id = &task["id"];
            tasks::run(
                &root,
                Some(who),
                json!({"op":"start","id":id,"version":1,"key":format!("{label}-{role}-start")}),
            )?;
            let req = json!({"op":"submit","id":id,"version":2,"result":"private-test-body","key":format!("{label}-{role}-submit")});
            let result = tasks::run(&root, Some(who), req.clone())?;
            Ok((req, result))
        };
        let [a, b] = thread::scope(|s| -> Result<_> {
            let a = s.spawn(|| submit(left, "left"));
            let b = s.spawn(|| submit(right, "right"));
            Ok([a.join().unwrap()?, b.join().unwrap()?])
        })?;
        let ids = [
            a.1["notice_ids"][0].as_str().unwrap().to_owned(),
            b.1["notice_ids"][0].as_str().unwrap().to_owned(),
        ];
        assert_ne!(ids[0], ids[1]);
        let before = fs::read_to_string(&log).unwrap_or_default();
        let team_lock = team::gate(&root, true)?;
        let enroll = global::enrollment_lock(&root)?;
        let barrier = Barrier::new(3);
        let deliver = |view| {
            barrier.wait();
            after_commit(&project, &grant, true, view)
        };
        let replies = thread::scope(|s| -> Result<_> {
            let first = s.spawn(|| deliver(a.1));
            let second = s.spawn(|| deliver(b.1));
            barrier.wait();
            thread::sleep(Duration::from_millis(90));
            drop(team_lock);
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let ready: i64 = db.conn.query_row(
                    "SELECT count(*) FROM messages WHERE id IN (?,?) AND route='pushing'",
                    params![ids[0], ids[1]],
                    |r| r.get(0),
                )?;
                if ready == 2 {
                    break;
                }
                ensure!(
                    Instant::now() < deadline,
                    "both messages must reach admission before releasing the enrollment lock"
                );
                thread::sleep(Duration::from_millis(10));
            }
            thread::sleep(Duration::from_millis(75));
            assert_eq!(fs::read_to_string(&log).unwrap_or_default(), before);
            drop(enroll);
            Ok([first.join().unwrap(), second.join().unwrap()])
        })?;
        for reply in replies {
            let notice = &reply["notifications"][0];
            assert_eq!(notice["role"], "owner");
            assert_eq!(notice["version"], 3);
            assert_eq!(notice["status"], "codex_queued", "{notice}");
        }
        let delivered = fs::read_to_string(&log)?;
        let delta = delivered.strip_prefix(&before).unwrap();
        assert_eq!(delta.matches(&owner.id.to_string()).count(), 2);
        for id in ids {
            assert_eq!(delta.matches(&id).count(), 1);
        }
        for (peer, request) in [(left, a.0), (right, b.0)] {
            assert_eq!(execute(&root, Some(peer), request)?["duplicate"], true);
        }
        assert_eq!(fs::read_to_string(&log)?, delivered);
    }
    Ok(())
}
