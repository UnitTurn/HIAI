use super::*;
use crate::identity::Host;
use std::{env, fs, process::Command};

#[test]
fn isolated_discussion_roles_replay_cursors_and_expiry() -> Result<()> {
    const KEY: &str = "HIAI_DISCUSSION_FIXTURE";
    if env::var_os(KEY).is_none() {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("project");
        fs::create_dir(&root)?;
        let mut child = Command::new(env::current_exe()?);
        child.env_clear().current_dir(root);
        for key in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(v) = env::var_os(key) {
                child.env(key, v);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "TMPDIR",
            "PATH",
        ] {
            child.env(key, dir.path());
        }
        let output = child
            .env(KEY, "1")
            .env("CODEX_HOME", dir.path().join("codex"))
            .env(
                "CODEX_APP_RUNTIME_CLI_PATH",
                dir.path().join("absent/codex.exe"),
            )
            .args([
                "--exact",
                "discuss::tests::isolated_discussion_roles_replay_cursors_and_expiry",
                "--nocapture",
            ])
            .output()?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let dir = env::current_dir()?;
    ensure!(
        dir.ends_with("project")
            && dir.parent().unwrap().canonicalize()?
                == Path::new(&env::var_os("USERPROFILE").unwrap()).canonicalize()?,
        "unsafe fixture"
    );
    let db = Store::open(&dir)?;
    let root = &db.root;
    let profile = Profile::discover()?;
    profile.enroll_project(root)?;
    team::bootstrap(&db)?;
    let [a, b, c, d, e] = std::array::from_fn(|_| Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    });
    let mut text = "version=1\n[team]\nname='discussion'\n".to_string();
    for (role, peer) in [
        ("alpha", a),
        ("beta", b),
        ("gamma", c),
        ("delta", d),
        ("editor", e),
    ] {
        text.push_str(&format!(
            "[[members]]\nrole='{role}'\nharness='codex'\nmode='existing'\ninstructions='test'\n"
        ));
        db.register(peer, "active", "hook")?;
        db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
            params![role,peer.to_string(),Uuid::new_v4().to_string()])?;
    }
    let spec = team::write_config(root, None, &text)?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
        params![Uuid::new_v4().to_string(), serde_json::to_string(&spec)?],
    )?;
    let call = |actor, request| run(root, Some(actor), request);
    assert_eq!(call(a, json!({"op":"list"}))?["groups"], json!([]));
    assert!(!storage::installed(&db.conn)?);
    let task = tasks::run(
        root,
        Some(a),
        json!({"op":"create","to":"@beta","title":"private task",
        "criteria":"not in group","key":"linked"}),
    )?["task"]["id"]
        .clone();
    let create = json!({"op":"create","title":"topic","members":["@beta","@gamma"],"task_id":task,"key":"new"});
    assert!(call(d, create.clone()).is_err());
    let view = call(a, create.clone())?;
    let id = view["group"]["id"].as_str().unwrap();
    assert_eq!(call(a, create)?["duplicate"], true);
    assert!(
        call(
            a,
            json!({"op":"create","title":"other","members":["@beta"],"key":"new"})
        )
        .is_err()
    );
    let show = |actor| call(actor, json!({"op":"show","id":id}));
    assert_eq!(show(b)?["group"]["task_id"], task);
    assert!(show(c)?["group"]["task_id"].is_null());
    assert!(!show(c)?.to_string().contains("private task"));
    assert!(show(d).is_err() && run(root, None, json!({"op":"show","id":id})).is_err());
    let invite =
        json!({"op":"invite","id":id,"members":["@delta","@editor"],"key":"invite","version":1});
    assert!(call(c, invite.clone()).is_err());
    assert_eq!(call(a, invite)?["group"]["version"], 2);
    for targets in [
        json!([]),
        json!(["@alpha"]),
        json!(["@beta", "@beta"]),
        json!(["@beta", "@gamma", "@delta", "@editor"]),
    ] {
        assert!(call(a,json!({"op":"request","id":id,"targets":targets,"text":"blocked","key":"reject","version":2})).is_err());
    }
    assert_eq!(show(b)?["group"]["asked"], json!([]));
    let ask = json!({"op":"request","id":id,"targets":["@beta","@gamma","@delta"],"text":"question","key":"ask","version":2});
    let asked = call(a, ask.clone())?;
    assert_eq!(asked["notifications"].as_array().unwrap().len(), 3);
    assert_eq!(call(a, ask)?["duplicate"], true);
    let count = || {
        db.conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
    };
    assert_eq!(count()?, 3);
    let notification = |peer: Peer| {
        db.conn.query_row(
            "SELECT id FROM messages WHERE dest=?",
            [peer.to_string()],
            |r| r.get::<_, String>(0),
        )
    };
    assert!(task_io::current_message(&db, &notification(b)?, b)?);
    let post = json!({"op":"post","id":id,"version":3,"key":"parallel","text":"reply"});
    let (one, two) = std::thread::scope(|s| {
        let x = s.spawn(|| call(b, post.clone()));
        let y = s.spawn(|| call(b, post.clone()));
        (x.join().unwrap(), y.join().unwrap())
    });
    assert_ne!(one?["duplicate"], two?["duplicate"]);
    assert_eq!(show(b)?["group"]["last_seq"], 2);
    for (n, peer) in [(4, c), (5, d)] {
        call(
            peer,
            json!({"op":"post","id":id,"version":n,"key":"reply","text":"fixture"}),
        )?;
    }
    db.conn
        .execute("UPDATE hiai_discuss_posts SET created_ms=1", [])?;
    let page = call(b, json!({"op":"read","id":id,"limit":2}))?;
    assert_eq!(page["next_after"], 2);
    assert_eq!(page["group"]["unread"], 3);
    assert!(task_io::current_message(&db, &notification(b)?, b)?);
    let ack = json!({"op":"ack","id":id,"through":2,"version":6,"key":"ack"});
    assert_eq!(call(b, ack.clone())?["group"]["unread"], 2);
    assert_eq!(call(b, ack)?["duplicate"], true);
    assert!(!task_io::current_message(&db, &notification(b)?, b)?);
    assert_eq!(show(c)?["group"]["read_through"], 0);
    assert_eq!(
        call(b, json!({"op":"read","id":id}))?["messages"][0]["seq"],
        3
    );
    for through in [1, 5] {
        assert!(
            call(
                b,
                json!({"op":"ack","id":id,"through":through,"version":6,"key":"bad"})
            )
            .is_err()
        );
    }
    db.conn.execute(
        "UPDATE hiai_native_roles SET token=? WHERE role='gamma'",
        [Uuid::new_v4().to_string()],
    )?;
    assert!(show(c).is_err());
    assert!(!task_io::current_message(&db, &notification(c)?, c)?);
    assert!(task_io::current_message(&db, &notification(d)?, d)?);
    db.conn
        .execute("UPDATE hiai_discussions SET expires_ms=1 WHERE id=?", [id])?;
    assert_eq!(show(d)?["group"]["state"], "expired");
    assert!(!task_io::current_message(&db, &notification(d)?, d)?);
    assert!(
        call(
            a,
            json!({"op":"post","id":id,"version":6,"key":"after","text":"late"})
        )
        .is_err()
    );
    assert_eq!(count()?, 3);
    let other = call(
        a,
        json!({"op":"create","title":"second","members":["@beta"],"key":"second"}),
    )?;
    let closed = call(
        a,
        json!({"op":"close","id":other["group"]["id"],"version":1,"key":"close"}),
    )?;
    assert_eq!(closed["group"]["state"], "closed");
    profile.detach(root)?;
    assert!(show(a).is_err());
    profile.enroll_project(root)?;
    assert!(show(a).is_err());
    assert_eq!(call(a, json!({"op":"list"}))?["groups"], json!([]));
    Ok(())
}
