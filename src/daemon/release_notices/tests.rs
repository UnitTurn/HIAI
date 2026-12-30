use super::*;
use crate::identity::{Host, Peer};
use std::{fs, process::Command};

const NEW: Version = [0, 9, 2];
const OLD: Version = [0, 9, 1];

#[test]
fn current_release_has_matching_copy_and_parseable_entries_without_fallback() -> Result<()> {
    use clap::Parser;

    // Keep the historical upgrade fixture below independent of this gate.
    let package = env!("CARGO_PKG_VERSION");
    let current = version(package)?;
    let note =
        body(current).with_context(|| format!("请为 HIAI {package} 添加本版内置发行说明"))?;
    assert!(!note.trim().is_empty());
    assert!(
        note.starts_with(&format!("HIAI {package} ")),
        "说明须准确标明当前版本"
    );
    assert_ne!(body(OLD), Some(note));
    for command in [
        "hiai memory list",
        "hiai task context <ID>",
        "hiai coord reports --pending",
        "hiai coord events",
    ] {
        assert!(note.contains(command), "发行说明缺少入口 {command}");
        // Parse the documented invocation, without executing it or loading a profile.
        let example = command.replace("<ID>", &Uuid::new_v4().to_string());
        crate::cli::Cli::try_parse_from(example.split_ascii_whitespace())?;
    }

    // An unlisted upgrade must not create a batch or borrow older text.
    let unlisted = [u32::MAX; 3];
    assert!(body(unlisted).is_none());
    let tmp = tempfile::tempdir()?;
    let dir = Dir(tmp.path().to_owned());
    stage(&dir, unlisted, Some(current))?;
    let journal = load(&dir)?.context("缺少版本基线")?;
    assert_eq!(journal.highest, unlisted);
    assert!(!journal.upgrade && journal.batch.is_none());
    Ok(())
}

fn project(home: &Path, name: &str, role: &str, host: Host) -> Result<(Store, Peer)> {
    let root = home.join(name);
    fs::create_dir(&root)?;
    let db = Store::open(&root)?;
    Profile::discover()?.enroll_project(&db.root)?;
    team::bootstrap(&db)?;
    let peer = Peer {
        host,
        id: Uuid::new_v4(),
    };
    db.register(peer, "active", "hook")?;
    let spec = team::write_config(
        &db.root,
        None,
        &format!(
            "version=1\n[team]\nname='fixture'\n[[members]]\nrole='{role}'\ntitle='lead'\nharness='{}'\nmode='existing'\ninstructions='private-fixture'\n",
            host.as_str()
        ),
    )?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
        params![Uuid::new_v4().to_string(), serde_json::to_string(&spec)?],
    )?;
    db.conn.execute(
        "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
        params![role, peer.to_string(), Uuid::new_v4().to_string()],
    )?;
    Ok((db, peer))
}

fn count(db: &Store) -> Result<i64> {
    Ok(db
        .conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))?)
}

fn only_silent(db: &mut Store, peer: Peer) -> Result<()> {
    assert_eq!(count(db)?, 1);
    assert!(!db.root.join(".hiai/signals").exists());
    let row = db
        .silent_inbox(peer, true)?
        .pop()
        .context("missing private inbox item")?;
    assert!(row.silent && row.kind == intent::Kind::Info && row.route == "silent");
    assert!(row.noticed_ms.is_none());
    assert_eq!(
        db.conn.query_row(
            "SELECT notice_at FROM messages WHERE id=?",
            [&row.id],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert!(row.read_ms.is_none() && row.reply_to.is_none());
    assert_eq!(row.sender, team::operator_id(db)?.unwrap().to_string());
    assert_eq!(row.body, body(NEW).unwrap());
    assert!(!row.body.contains("private-fixture") && !row.body.contains(&peer.id.to_string()));
    assert!(db.inbox(peer, false)?.is_empty());
    assert!(db.claim(peer, None, true)?.unwrap().is_empty());
    let side_effects: i64 = db.conn.query_row(
        "SELECT (SELECT count(*) FROM hiai_team_jobs)
        +(SELECT count(*) FROM receivers)+(SELECT count(*) FROM sqlite_schema WHERE name IN
          ('hiai_task_notices','hiai_push_recovery','hiai_codex_wakes','hiai_managed_tasks'))",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(side_effects, 0);
    Ok(())
}

#[test]
fn global_upgrade_silent_once_across_projects_crash_and_downgrade() -> Result<()> {
    const CHILD: &str = "HIAI_RELEASE_FIXTURE_ONLY";
    if env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir()?;
        let mut cmd = Command::new(env::current_exe()?);
        cmd.current_dir(home.path()).env_clear();
        for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        for name in [
            "USERPROFILE",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "TMPDIR",
            "TMP",
            "TEMP",
            "PATH",
        ] {
            cmd.env(name, home.path());
        }
        let out=cmd.env(CHILD,"1").env("CODEX_HOME",home.path().join("codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH",home.path().join("absent/codex.exe"))
            .args(["--exact","daemon::release_notices::tests::global_upgrade_silent_once_across_projects_crash_and_downgrade","--nocapture"])
            .output()?;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return Ok(());
    }
    let home = env::current_dir()?;
    ensure!(
        home.canonicalize()? == Path::new(&env::var_os("USERPROFILE").unwrap()).canonicalize()?
            && !home.join(".hiai-user").exists(),
        "unsafe fixture home"
    );
    let profile = Profile::discover()?;
    let dir = Dir::open(true)?.unwrap();
    let global_bin = home.join(".local").join("bin");
    fs::create_dir_all(&global_bin)?;
    let program = global_bin.join(if cfg!(windows) { "hiai.exe" } else { "hiai" });
    fs::write(&program, b"inert")?;
    assert!(!installed(&profile, &program)?);
    let marker = profile.user_files().join("global-origin.txt");
    fs::write(&marker, b"unrelated")?;
    assert!(!installed(&profile, &program)?);
    fs::write(&marker, format!("\"{}\"\n{{}}", program.display()))?;
    assert!(installed(&profile, &program)?);
    // The actual test binary is outside this fake global installation.
    observe(&dir)?;
    resume(&dir)?;
    assert!(status(&dir).is_none() && !dir.0.join(JOURNAL).exists());

    let (mut a, lead_a) = project(&home, "one", "lead", Host::Codex)?;
    let (mut b, lead_b) = project(&home, "two", "lead", Host::Agy)?;
    let (alias, _) = project(&home, "lookalike", "editor", Host::Codex)?;
    let (stopped, _) = project(&home, "inactive", "lead", Host::Codex)?;
    stopped
        .conn
        .execute("UPDATE hiai_team_runtime SET revision=NULL", [])?;
    let (revoked, _) = project(&home, "revoked", "lead", Host::Codex)?;
    let (replaced, _) = project(&home, "replacement", "lead", Host::Codex)?;
    stage(&dir, OLD, None)?;
    assert_eq!(status(&dir).unwrap()["state"], "baseline");
    stage(&dir, NEW, Some(OLD))?;
    assert_eq!(status(&dir).unwrap()["state"], "preparing");
    assert_eq!(count(&a)?, 0);
    let lib = Library::new(None)?;
    let mut journal = load(&dir)?.unwrap();
    journal.batch = Some(capture(&profile, &lib, journal.started_ms)?);
    save(&dir, &journal)?;
    let batch = journal.batch.as_ref().unwrap();
    assert_eq!((batch.pending.len(), batch.skipped), (4, 2));
    let grant = profile.registered_id(&a.root).unwrap();
    let target = batch
        .pending
        .iter()
        .find(|t| t.grant.to_string() == grant)
        .unwrap();
    // Two concurrent attempts at the same delivery. Simulate interruption
    // immediately after the local commit, before saving aggregate counters.
    let succeeded = std::thread::scope(|s| {
        let run = || deliver(&lib, target, NEW, journal.started_ms).unwrap_or(false);
        let first = s.spawn(run);
        let second = s.spawn(run);
        first.join().unwrap() | second.join().unwrap()
    });
    assert!(succeeded);
    assert_eq!(count(&a)?, 1);
    assert_eq!(count(&b)?, 0);
    profile.detach(&revoked.root)?;
    replaced.conn.execute(
        "UPDATE hiai_native_roles SET token=?",
        [Uuid::new_v4().to_string()],
    )?;
    let held = global::enrollment_lock(&b.root)?;
    process(&dir, &profile, NEW)?;
    assert_eq!(status(&dir).unwrap()["pending"], 1);
    drop(held);
    stage(&dir, NEW, Some(NEW))?;
    process(&dir, &profile, NEW)?;
    assert_eq!(
        status(&dir).unwrap(),
        json!({"version":"0.9.2","written":2,"skipped":4,"pending":0,"state":"complete"})
    );
    let (late, _) = project(&home, "late", "lead", Host::Codex)?;
    stage(&dir, OLD, Some(NEW))?;
    process(&dir, &profile, OLD)?;
    stage(&dir, NEW, Some(OLD))?;
    process(&dir, &profile, NEW)?;
    for db in [&alias, &stopped, &revoked, &replaced, &late] {
        assert_eq!(count(db)?, 0);
    }
    only_silent(&mut a, lead_a)?;
    only_silent(&mut b, lead_b)?;
    assert!(a.silent_inbox(lead_b, true)?.is_empty());
    assert!(b.silent_inbox(lead_a, true)?.is_empty());
    Ok(())
}
