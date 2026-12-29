use super::*;
use crate::team_registry::{Member, Provision};

fn sample() -> (Job, Member, Value) {
    let peer = Peer {
        id: Uuid::new_v4(),
        host: Host::Codex,
    };
    let member = Member {
        role: "writer".into(),
        title: "作家".into(),
        instructions: "按材料拟稿".into(),
        harness: Host::Codex,
        provision: Provision::Managed,
    };
    let job = Job {
        id: Uuid::new_v4().to_string(),
        grant: Uuid::new_v4().to_string(),
        task: Uuid::new_v4().to_string(),
        version: 3,
        role: "writer".into(),
        peer,
        revision: Uuid::new_v4().to_string(),
    };
    let view = json!({"actor":"writer","members":[
            {"role":"writer","eligible":true},{"role":"review","title":"审稿","eligible":true},
            {"role":"frozen","eligible":false}],
        "task":{"id":job.task,"parent_id":"root","state":"working","owner":"writer",
            "reviewer":"lead","title":"摘要","criteria":"中文三段","context":"引用文字",
            "feedback":"修改首段","feedback_kind":"rework","depends_on":["required"],
            "version":job.version,"stale":false,"allowed":["delegate","plan","submit","handoff"]},
        "tasks":[
            {"id":"required","parent_id":"root","state":"done","stale":false,"result":"授权依赖"},
            {"id":"other","parent_id":"root","state":"done","stale":false,"result":"无关兄弟"},
            {"id":"b","parent_id":"other","state":"done","stale":false,"result":"隐藏后代"}
        ],"events":[{"task_id":job.task,"detail":"不可信事件"}]});
    (job, member, view)
}

#[test]
fn only_typed_current_decisions_and_scoped_materials() -> Result<()> {
    let (job, member, mut view) = sample();
    let turn = Turn::prepare(&job, &member, &view)?;
    for expected in ["授权依赖", "修改首段", "@review"] {
        assert!(turn.prompt.contains(expected))
    }
    for private in [
        "无关兄弟",
        "隐藏后代",
        "不可信事件",
        "frozen",
        &job.id,
        &job.task,
        &job.revision,
        &job.peer.to_string(),
    ] {
        assert!(!turn.prompt.contains(private));
    }
    let valid = r#"{"op":"submit","result":"第一段"}"#;
    assert_eq!(
        turn.decode(valid)?,
        Reply::Actions(vec![serde_json::from_str::<Value>(valid)?])
    );
    for bad in [
        r#"{"op":"submit","result":"x","actor":"lead"}"#,
        r#"{"op":"submit","result":"x","id":"wrong"}"#,
        r#"{"op":"submit","result":"x","result":"y"}"#,
        r#"{"op":"submit","op":"submit","result":"ok"}"#,
        r#"{"op":"submit","result":"x"} trailing"#,
        r#"{"op":"approve"}"#,
        r#"{"op":"takeover","to":"@writer","reason":"x"}"#,
        r#"{"op":"handoff","to":"@writer","reason":"x"}"#,
        r#"{"op":"handoff","to":"@frozen","reason":"x"}"#,
        r#"{"op":"plan","steps":[]}"#,
        r#"{"op":"plan","steps":[{"ref":"a","to":"@review","title":"a","criteria":"x","actor":"lead"}]}"#,
        "普通回复",
        "[]",
        "null",
    ] {
        assert!(turn.decode(bad).is_err(), "{bad}");
    }
    let step = json!({"ref":"a","to":"@review","title":"a","criteria":"x"});
    assert!(
        turn.decode(&json!({"op":"plan","steps":[step]}).to_string())
            .is_ok()
    );
    assert!(
        turn.decode(&json!({"op":"plan","steps":vec![step;4]}).to_string())
            .is_err()
    );
    view["task"]["stale"] = json!(true);
    assert!(Turn::prepare(&job, &member, &view).is_err());
    Ok(())
}

#[test]
fn handoff_and_join_do_not_promote_ordinary_replies() -> Result<()> {
    let (job, member, mut view) = sample();
    view["task"]["owner"] = json!("lead");
    view["task"]["handoff"] = json!({"to":"writer","reason":"需要拟稿"});
    view["task"]["allowed"] = json!(["accept", "decline"]);
    let turn = Turn::prepare(&job, &member, &view)?;
    let accept = r#"{"op":"accept","next":{"op":"submit","result":"文稿"}}"#;
    assert_eq!(
        turn.decode(accept)?,
        Reply::Actions(vec![
            json!({"op":"accept"}),
            json!({"op":"submit","result":"文稿"})
        ])
    );
    assert_eq!(turn.decode(r#"{"op":"blocked"}"#)?, Reply::Blocked);
    for invalid in [
        r#"{"op":"accept","next":{"op":"blocked"}}"#,
        r#"{"op":"accept"}"#,
        r#"{"op":"submit","result":"绕过接手"}"#,
        r#"{"op":"accept","next":{"op":"accept"}}"#,
    ] {
        assert!(turn.decode(invalid).is_err())
    }
    view["tasks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"child","parent_id":job.task,
        "state":"working","result":"草稿","stale":false}));
    let waiting = Turn::prepare(&job, &member, &view)?;
    assert!(waiting.decode(accept).is_err());
    assert!(waiting.decode(r#"{"op":"accept"}"#).is_ok());
    assert!(!waiting.prompt.contains("草稿"));
    view["task"]["owner"] = json!("writer");
    view["task"]["handoff"] = Value::Null;
    view["task"]["allowed"] = json!(["submit", "delegate", "plan"]);
    assert!(Turn::prepare(&job, &member, &view).is_err());
    view["tasks"][3]["state"] = json!("done");
    let join = Turn::prepare(&job, &member, &view)?;
    assert!(join.prompt.contains("草稿"));
    assert!(
        join.decode(r#"{"op":"delegate","to":"@review","title":"x","criteria":"x"}"#)
            .is_err()
    );
    Ok(())
}

// Only a child of this test binary sees the temporary account. It has no
// account credentials, CLI paths, current session identity or network client.
fn isolated(test: &str) -> Result<()> {
    use std::{env, process::Command};
    let home = tempfile::tempdir()?;
    let mut child = Command::new(env::current_exe()?);
    child.env_clear().current_dir(home.path());
    for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
        if let Some(value) = env::var_os(key) {
            child.env(key, value);
        }
    }
    for key in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "PATH",
    ] {
        child.env(key, home.path());
    }
    let out = child
        .env("HIAI_MANAGED_TEST_HOME", home.path())
        .env("CODEX_HOME", home.path().join(".codex"))
        .args(["--exact", test, "--nocapture"])
        .output()?;
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

const TEAM: &str = r#"version=1
[team]
name="临时项目"
[[members]]
role="writer"
harness="codex"
instructions="主笔，汇总结果"
[[members]]
role="review"
harness="agy"
instructions="审阅文字"
[[members]]
role="helper"
harness="codex"
instructions="提取要点"
"#;

fn fixture() -> Result<Store> {
    let home = std::env::current_dir()?.canonicalize()?;
    let profile = Profile::discover()?;
    assert_eq!(profile.user_files().parent().unwrap().canonicalize()?, home);
    assert_eq!(
        Path::new(&std::env::var_os("HIAI_MANAGED_TEST_HOME").unwrap()).canonicalize()?,
        home
    );
    let path = home.join(Uuid::new_v4().to_string());
    std::fs::create_dir(&path)?;
    let db = Store::open(&path)?;
    profile.enroll_project(&db.root)?;
    team::write_config(&db.root, None, TEAM)?;
    team::start_with(
        &db,
        None,
        Duration::from_secs(1),
        false,
        false,
        &|_, host, prior, prompt, _| {
            assert!(prior.is_none());
            let answer = prompt
                .lines()
                .last()
                .unwrap()
                .strip_prefix("Required response: ")
                .unwrap();
            Ok((
                Peer {
                    host,
                    id: Uuid::new_v4(),
                },
                answer.to_owned(),
            ))
        },
    )?;
    Ok(db)
}

fn create(db: &Store, key: &str) -> Result<Value> {
    let req = json!({"op":"create","key":key,"title":"草拟两段作品",
        "to":"@writer","context":"给定材料","criteria":"两段完整文稿"});
    let result = tasks::run(&db.root, None, req)?;
    Ok(result["task"].clone())
}

fn read(db: &Store, task: &Value) -> Result<Value> {
    let mut view = tasks::run(&db.root, None, json!({"op":"show","id":task["id"]}))?;
    annotate(&db.root, &mut view)?;
    Ok(view)
}

fn operator(db: &Store, task: &Value, mut req: Value) -> Result<Value> {
    req["id"] = task["id"].clone();
    req["version"] = task["version"].clone();
    req["key"] = json!(Uuid::new_v4().to_string());
    tasks::run(&db.root, None, req)
}

fn reply(db: &Store, role: &str, expected: &str, decision: Value) -> Result<()> {
    let wanted = team::lookup(db, role)?;
    let id: String = db.conn.query_row(
        "SELECT id FROM hiai_managed_tasks WHERE phase='pending' ORDER BY updated_ms,id LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let mut called = false;
    pump_with(
        &db.root,
        Box::new(|root, peer, prompt, confirm| {
            assert_eq!(root, db.root);
            assert_eq!(peer, wanted);
            assert!(prompt.contains(expected), "{prompt}");
            assert!(!prompt.contains(&peer.to_string()));
            confirm(peer)?;
            called = true;
            Ok((peer, decision.to_string()))
        }),
    )?;
    let phase: String = db.conn.query_row(
        "SELECT phase FROM hiai_managed_tasks WHERE id=?",
        [&id],
        |r| r.get(0),
    )?;
    assert!(
        called && phase == "applied",
        "expected {role}, called={called}, phase={phase}"
    );
    Ok(())
}

fn no_call(db: &Store) -> Result<()> {
    pump_with(
        &db.root,
        Box::new(|_, _, _, _| panic!("unexpected provider exchange")),
    )
}

#[test]
fn managed_tree_and_handoff() -> Result<()> {
    if std::env::var_os("HIAI_MANAGED_TEST_HOME").is_none() {
        return isolated("task_managed::tests::managed_tree_and_handoff");
    }
    let db = fixture()?;
    let writer = team::lookup(&db, "writer")?;
    let parent = create(&db, "plan")?;
    assert!(
        tasks::run(
            &db.root,
            Some(writer),
            json!({"op":"show","id":parent["id"]})
        )
        .is_err()
    );
    assert_eq!(read(&db, &parent)?["task"]["managed"]["status"], "pending");
    reply(
        &db,
        "writer",
        "给定材料",
        json!({"op":"plan","steps":[
            {"ref":"a","title":"第一段","to":"@helper","criteria":"单段"},
            {"ref":"b","title":"第二段","to":"@review","criteria":"与前段衔接","needs":["a"]}
        ]}),
    )?;
    let tree = read(&db, &parent)?;
    assert_eq!(tree["task"]["owner"], "writer");
    assert_eq!(tree["task"]["state"], "working");
    assert!(
        tree["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["state"] == "blocked")
    );
    reply(
        &db,
        "helper",
        "第一段",
        json!({"op":"submit","result":"段落甲"}),
    )?;
    reply(&db, "writer", "段落甲", json!({"op":"approve"}))?;
    reply(
        &db,
        "review",
        "段落甲",
        json!({"op":"submit","result":"乙初稿"}),
    )?;
    reply(
        &db,
        "writer",
        "乙初稿",
        json!({"op":"rework","reason":"补充衔接句"}),
    )?;
    reply(
        &db,
        "review",
        "补充衔接句",
        json!({"op":"submit","result":"段落乙"}),
    )?;
    reply(&db, "writer", "段落乙", json!({"op":"approve"}))?;
    reply(
        &db,
        "writer",
        "段落乙",
        json!({"op":"submit","result":"段落甲\n段落乙"}),
    )?;
    let joined = read(&db, &parent)?;
    assert_eq!(joined["task"]["state"], "review");
    assert_eq!(joined["task"]["result"], "段落甲\n段落乙");
    let done = operator(&db, &joined["task"], json!({"op":"approve"}))?;
    assert_eq!(done["task"]["state"], "done");

    let original = create(&db, "handoff")?;
    reply(
        &db,
        "writer",
        "给定材料",
        json!({"op":"handoff","to":"@review","reason":"转交文字审阅"}),
    )?;
    let invited = read(&db, &original)?;
    assert_eq!(invited["task"]["owner"], "writer");
    reply(
        &db,
        "review",
        "转交文字审阅",
        json!({"op":"accept","next":{"op":"submit","result":"校对稿"}}),
    )?;
    let accepted = read(&db, &original)?;
    assert_eq!(accepted["task"]["owner"], "review");
    assert_eq!(accepted["task"]["state"], "review");
    no_call(&db)
}

#[test]
fn parent_transfer_preserves_child_work_and_redirects_review() -> Result<()> {
    if std::env::var_os("HIAI_MANAGED_TEST_HOME").is_none() {
        return isolated(
            "task_managed::tests::parent_transfer_preserves_child_work_and_redirects_review",
        );
    }
    let db = fixture()?;
    let parent = create(&db, "transfer")?;
    reply(
        &db,
        "writer",
        "给定材料",
        json!({"op":"delegate","to":"@helper","title":"整理事实","criteria":"列出原文事实"}),
    )?;
    let active = read(&db, &parent)?;
    let changed = operator(
        &db,
        &active["task"],
        json!({"op":"takeover","to":"@review","reason":"更换负责人"}),
    )?;
    assert_eq!(changed["task"]["owner"], "review");
    reply(
        &db,
        "helper",
        "整理事实",
        json!({"op":"submit","result":"已知事实甲"}),
    )?;
    reply(&db, "review", "已知事实甲", json!({"op":"approve"}))?;
    reply(
        &db,
        "review",
        "已知事实甲",
        json!({"op":"submit","result":"汇总稿"}),
    )?;
    let joined = read(&db, &parent)?;
    assert_eq!(joined["task"]["owner"], "review");
    assert_eq!(joined["task"]["state"], "review");
    assert!(
        joined["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "approve" && e["actor"] == "review")
    );
    no_call(&db)
}

#[test]
fn blocked_is_not_a_task_action_or_an_invalid_reply() -> Result<()> {
    if std::env::var_os("HIAI_MANAGED_TEST_HOME").is_none() {
        return isolated("task_managed::tests::blocked_is_not_a_task_action_or_an_invalid_reply");
    }
    let db = fixture()?;
    for (key, response, detail) in [
        ("blocked", r#"{"op":"blocked"}"#, "受阻，需要人工处理"),
        ("malformed", "invalid-json", "格式或动作无效"),
        (
            "extra",
            r#"{"op":"blocked","reason":"private-text"}"#,
            "格式或动作无效",
        ),
    ] {
        let task = create(&db, key)?;
        let before = read(&db, &task)?;
        let mut called = false;
        pump_with(
            &db.root,
            Box::new(|_, peer, _, confirm| {
                confirm(peer)?;
                called = true;
                Ok((peer, response.to_owned()))
            }),
        )?;
        assert!(called);
        no_call(&db)?;
        let after = read(&db, &task)?;
        assert_eq!(after["events"], before["events"]);
        assert_eq!(after["task"]["state"], "ready");
        assert_eq!(after["task"]["version"], task["version"]);
        assert_eq!(after["task"]["allowed"], before["task"]["allowed"]);
        let managed = &after["task"]["managed"];
        assert_eq!(managed["status"], "failed");
        assert!(managed["detail"].as_str().unwrap().contains(detail));
        assert!(!after.to_string().contains("private-text"));
    }
    Ok(())
}

#[test]
fn limits_are_user_owned_and_invalid_values_stop_delivery() -> Result<()> {
    if std::env::var_os("HIAI_MANAGED_TEST_HOME").is_none() {
        return isolated(
            "task_managed::tests::limits_are_user_owned_and_invalid_values_stop_delivery",
        );
    }
    let db = fixture()?;
    let limits = Profile::discover()?.user_files().join("task-limits.toml");
    std::fs::write(db.root.join("task-limits.toml"), "per_project_24h=4096")?;
    for (key, body, detail) in [
        ("disabled", "per_task = 0", "暂停"),
        ("unknown", "per_day = 80", "无效"),
        ("range", "per_tree = 1025", "无效"),
        ("negative", "per_task = -1", "无效"),
        ("empty", "", "无效"),
    ] {
        let task = create(&db, key)?;
        std::fs::write(&limits, body)?;
        no_call(&db)?;
        let shown = read(&db, &task)?;
        assert_eq!(shown["task"]["managed"]["status"], "failed");
        assert!(
            shown["task"]["managed"]["detail"]
                .as_str()
                .unwrap()
                .contains(detail)
        );
    }
    std::fs::write(&limits, "per_project_24h=1")?;
    let _ = create(&db, "first")?;
    reply(
        &db,
        "writer",
        "给定材料",
        json!({"op":"submit","result":"稿件"}),
    )?;
    let blocked = create(&db, "second")?;
    no_call(&db)?;
    assert!(
        read(&db, &blocked)?["task"]["managed"]["detail"]
            .as_str()
            .unwrap()
            .contains("上限")
    );
    std::fs::write(&limits, "per_project_24h=2")?;
    no_call(&db)?;
    let _ = create(&db, "new-assignment")?;
    reply(
        &db,
        "writer",
        "给定材料",
        json!({"op":"submit","result":"新稿"}),
    )?;
    Ok(())
}

#[test]
fn private_permits_replay_cancellation_and_budget() -> Result<()> {
    if std::env::var_os("HIAI_MANAGED_TEST_HOME").is_none() {
        return isolated("task_managed::tests::private_permits_replay_cancellation_and_budget");
    }
    let mut db = fixture()?;
    let writer = team::lookup(&db, "writer")?;
    let op = team::operator_id(&db)?.unwrap();
    db.record(crate::store::Outgoing {
        from: op,
        to: writer,
        body: r#"{"op":"submit","result":"ordinary"}"#,
        parent: None,
        request_key: None,
        wait: Duration::ZERO,
        lease: None,
        resume: None,
    })?;
    no_call(&db)?;
    let original = create(&db, "wrong-session")?;
    pump_with(
        &db.root,
        Box::new(|_, peer, _, confirm| {
            confirm(peer)?;
            Ok((op, r#"{"op":"submit","result":"untrusted"}"#.into()))
        }),
    )?;
    let failed = read(&db, &original)?;
    assert_eq!(failed["task"]["managed"]["status"], "failed");
    assert_eq!(failed["task"]["state"], "ready");
    assert!(!failed.to_string().contains("untrusted"));
    db.conn.execute(
        "UPDATE hiai_managed_tasks SET phase='pending' WHERE phase='provider'",
        [],
    )?;
    no_call(&db)?;
    assert_eq!(read(&db, &original)?["task"]["managed"]["status"], "failed");
    let forged = create(&db, "forged")?;
    db.conn.execute(
        "UPDATE hiai_managed_tasks SET id=? WHERE task_id=?",
        params![Uuid::new_v4().to_string(), forged["id"].as_str()],
    )?;
    no_call(&db)?;
    assert_eq!(read(&db, &forged)?["task"]["managed"]["status"], "failed");
    let interrupted = create(&db, "interrupted")?;
    db.conn.execute(
        "UPDATE hiai_managed_tasks SET phase='running',updated_ms=0 WHERE task_id=?",
        [interrupted["id"].as_str()],
    )?;
    no_call(&db)?;
    assert_eq!(
        read(&db, &interrupted)?["task"]["managed"]["status"],
        "unknown"
    );
    let stop = create(&db, "cancel")?;
    pump_with(
        &db.root,
        Box::new(|_, peer, _, confirm| {
            confirm(peer)?;
            operator(&db, &stop, json!({"op":"cancel","reason":"停止任务"}))?;
            Ok((peer, r#"{"op":"submit","result":"late"}"#.into()))
        }),
    )?;
    assert_eq!(read(&db, &stop)?["task"]["state"], "cancelled");
    let limited = create(&db, "budget")?;
    for _ in 0..6 {
        reply(
            &db,
            "writer",
            "给定材料",
            json!({"op":"submit","result":"待验稿"}),
        )?;
        let submitted = read(&db, &limited)?;
        operator(
            &db,
            &submitted["task"],
            json!({"op":"rework","reason":"请再修改"}),
        )?;
    }
    no_call(&db)?;
    let last = read(&db, &limited)?;
    assert_eq!(last["task"]["managed"]["status"], "failed");
    assert!(
        last["task"]["managed"]["detail"]
            .as_str()
            .unwrap()
            .contains("上限")
    );
    let stale = create(&db, "revoke")?;
    Profile::discover()?.detach(&db.root)?;
    no_call(&db)?;
    assert_eq!(
        db.conn.query_row(
            "SELECT phase FROM hiai_managed_tasks WHERE task_id=?",
            [stale["id"].as_str()],
            |r| r.get::<_, String>(0)
        )?,
        "pending"
    );
    Ok(())
}
