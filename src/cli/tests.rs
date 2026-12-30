#[cfg(windows)]
use super::run_checked;
use super::{Action, Cli, auth::mixed_action};
#[cfg(windows)]
use crate::{
    events,
    global::Profile,
    identity::{Host, Peer},
    store::Store,
};
#[cfg(windows)]
use anyhow::{Result, ensure};
use clap::Parser;
#[cfg(windows)]
use serde_json::json;
#[cfg(windows)]
use std::env;
#[cfg(windows)]
use uuid::Uuid;

#[cfg(windows)]
#[test]
fn mixed_task_requires_the_desktop_and_never_refreshes_its_own_proof() -> Result<()> {
    const CHILD: &str = "HIAI_TASK_CLI_FIXTURE";
    if env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir()?;
        let mut cmd = std::process::Command::new(env::current_exe()?);
        cmd.env_clear().current_dir(dir.path());
        for name in ["SystemRoot", "WINDIR", "LANG", "SystemDrive"] {
            if let Some(value) = env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for name in [
            "USERPROFILE",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "TMPDIR",
            "PATH",
        ] {
            cmd.env(name, dir.path());
        }
        let child = cmd
            .args([
                "--exact",
                "cli::tests::mixed_task_requires_the_desktop_and_never_refreshes_its_own_proof",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("CODEX_THREAD_ID", Uuid::new_v4().to_string())
            .env("ANTIGRAVITY_CONVERSATION_ID", Uuid::new_v4().to_string())
            .env("CODEX_HOME", dir.path().join("codex"))
            .env(
                "CODEX_APP_RUNTIME_CLI_PATH",
                dir.path().join("missing/codex.exe"),
            )
            .output()?;
        ensure!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "isolated task assertion failed: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }
    let agy = Peer::new(Host::Agy, &env::var("ANTIGRAVITY_CONVERSATION_ID")?)?;
    let codex = Peer::new(Host::Codex, &env::var("CODEX_THREAD_ID")?)?;
    let root = env::current_dir()?.join("project");
    std::fs::create_dir(&root)?;
    env::set_current_dir(&root)?;
    let profile = Profile::discover()?;
    let db = Store::open(&root)?;
    ensure!(profile.enroll_project(&db.root)?, "fixture project");
    crate::team::bootstrap(&db)?;
    let spec = crate::team::write_config(
        &db.root,
        None,
        "version=1\n[team]\nname='fixture'\n[[members]]\nrole='owner'\nharness='agy'\nmode='existing'\ninstructions='test'\n[[members]]\nrole='left'\nharness='codex'\nmode='existing'\ninstructions='test'\n",
    )?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
        rusqlite::params![Uuid::new_v4().to_string(), serde_json::to_string(&spec)?],
    )?;
    for (role, peer) in [("owner", agy), ("left", codex)] {
        db.register(peer, "active", "hook")?;
        db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
                rusqlite::params![role,peer.to_string(),Uuid::new_v4().to_string()])?;
    }
    let stamp = || {
        db.conn.query_row(
            "SELECT touched FROM peers WHERE address=?",
            [agy.to_string()],
            |r| r.get::<_, i64>(0),
        )
    };
    let original = stamp()?;
    let command = |id: Peer| {
        Cli::try_parse_from([
            "hiai",
            "--project",
            root.to_str().unwrap(),
            "--as",
            &id.to_string(),
            "task",
            "create",
            "@left",
            "fixture",
            "--criteria",
            "check",
            "-k",
            "test",
        ])
    };
    assert!(run_checked(command(agy)?, || false).is_err());
    assert!(run_checked(command(codex)?, crate::agy_origin::test_parent).is_err());
    let created = run_checked(command(agy)?, crate::agy_origin::test_parent)?;
    assert_eq!(created["actor"], "owner");
    assert_eq!(created["task"]["owner"], "left");
    let coord = |peer: Peer, args: &[&str]| {
        Cli::try_parse_from(
            [
                "hiai",
                "--project",
                root.to_str().unwrap(),
                "--as",
                &peer.to_string(),
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
    };
    let note = json!({"op":"remember","scope":"role","role":"@owner",
            "key":"self-note","title":"fixture","text":"fixture","source":"fixture"})
    .to_string();
    let write = ["memory", "apply", &note];
    assert!(run_checked(coord(agy, &write)?, || false).is_err());
    assert!(run_checked(coord(codex, &write)?, crate::agy_origin::test_parent).is_err());
    let saved = run_checked(coord(agy, &write)?, crate::agy_origin::test_parent)?;
    assert_eq!(saved["memory"]["author"], "owner");
    assert_eq!(saved["duplicate"], false);
    let events = run_checked(
        coord(agy, &["coord", "events"])?,
        crate::agy_origin::test_parent,
    )?;
    assert_eq!(events["actor"], "owner");
    let context = run_checked(
        coord(
            agy,
            &["task", "context", created["task"]["id"].as_str().unwrap()],
        )?,
        crate::agy_origin::test_parent,
    )?;
    assert_eq!(context["actor"], "owner");
    assert_eq!(stamp()?, original);
    // A live synthetic receiver consumes the opposite direction locally.
    // Never discover an AGY hub or submit anything to a real host.
    let lease = events::Lease::acquire(&db.root, agy)?;
    db.conn.execute(
        "INSERT INTO receivers(address,role,nonce,expires) VALUES(?,'hook',?,?)",
        rusqlite::params![agy.to_string(), lease.nonce, crate::store::now() + 120_000],
    )?;
    let to_agy = crate::task_io::execute(
        &db.root,
        Some(codex),
        json!({
            "op":"create","to":"@owner","title":"synthetic","criteria":"done","key":"reverse"
        }),
    )?;
    assert_eq!(to_agy["notifications"][0]["status"], "hook_signal");
    let mine = Cli::try_parse_from([
        "hiai",
        "--project",
        root.to_str().unwrap(),
        "--as",
        &agy.to_string(),
        "task",
        "mine",
    ])?;
    let owned = run_checked(mine, crate::agy_origin::test_parent)?;
    assert!(
        owned["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == to_agy["task"]["id"])
    );
    db.release(&lease)?;
    assert_eq!(stamp()?, original);
    db.conn.execute(
        "UPDATE peers SET touched=0 WHERE address=?",
        [agy.to_string()],
    )?;
    assert!(run_checked(command(agy)?, crate::agy_origin::test_parent).is_err());
    assert!(run_checked(coord(agy, &write)?, crate::agy_origin::test_parent).is_err());
    assert_eq!(stamp()?, 0);
    Ok(())
}

#[test]
fn mixed_outgoing_requires_an_explicit_role_before_opening_mail() {
    let allowed = |args: &[&str]| {
        let cli = Cli::try_parse_from(["hiai"].into_iter().chain(args.iter().copied())).unwrap();
        mixed_action(&cli.cmd)
    };
    for command in ["send", "ask"] {
        assert!(allowed(&[command, "@审核_1", "-"]));
        for to in [
            "审核_1",
            "通信开发",
            "codex",
            "agy",
            "agy-cli",
            "@",
            "@@dev",
            "＠dev",
            "@dev ",
            "codex:cd000000-eeee-4ccc-bbbb-000000000002",
            "@agy:ab000000-eeee-4bbb-bbbb-000000000001",
        ] {
            assert!(!allowed(&[command, to, "-"]), "{command} {to}");
        }
    }
    assert!(allowed(&["send", "@dev", "-", "--silent"]));
    assert!(allowed(&["inbox", "--peek"]));
    assert!(!allowed(&["inbox", "--all"]));
    assert!(!allowed(&["whoami"]));
    assert!(!allowed(&["team", "status"]));
}

#[test]
fn board_fps_is_optional_and_bounded() {
    let parse = |args: &[&str]| {
        Cli::try_parse_from(args).map(|cli| match cli.cmd {
            Action::Board { fps, .. } => fps,
            _ => unreachable!(),
        })
    };
    assert_eq!(parse(&["hiai", "board"]).unwrap(), None);
    for n in [1u8, 60, 120] {
        let value = n.to_string();
        assert_eq!(parse(&["hiai", "board", "--fps", &value]).unwrap(), Some(n));
    }
    for s in ["0", "121", "-1", "1.5", "abc"] {
        assert!(parse(&["hiai", "board", "--fps", s]).is_err());
    }
}
