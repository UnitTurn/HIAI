//! A child test process gets a disposable user and explicitly scoped
//! project. Neither a native executable nor an installed hook is used.
use super::*;
use std::{env, fs, process::Command};

pub(in crate::health) fn isolated(
    name: &str,
    case: impl FnOnce(&Profile, &Path) -> Result<()>,
) -> Result<()> {
    const CHILD: &str = "HIAI_TEST_HEALTH_B_CHILD";
    if env::var_os(CHILD).is_none() {
        let base = env::temp_dir();
        ensure!(base.is_absolute(), "invalid test root");
        for parent in base.ancestors() {
            let meta = parent.symlink_metadata()?;
            ensure!(!meta.is_symlink(), "symbolic test root");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "reparse point in test root"
                );
            }
            for file in [".git", ".hiai", "team.toml"] {
                ensure!(!parent.join(file).try_exists()?, "unsafe fixture ancestor");
            }
        }
        let tmp = tempfile::tempdir_in(&base)?;
        let root = tmp.path();
        for d in ["home", "home/codex", "work", "tmp"] {
            fs::create_dir(root.join(d))?;
        }
        let mut cmd = Command::new(env::current_exe()?);
        cmd.env_clear().current_dir(root.join("work"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
            if let Some(val) = env::var_os(key) {
                cmd.env(key, val);
            }
        }
        for key in ["USERPROFILE", "HOME", "LOCALAPPDATA", "APPDATA", "PATH"] {
            cmd.env(key, root.join("home"));
        }
        for key in ["TMPDIR", "TEMP", "TMP"] {
            cmd.env(key, root.join("tmp"));
        }
        let child = cmd
            .env(CHILD, name)
            .env("CODEX_HOME", root.join("home/codex"))
            .env("CODEX_APP_RUNTIME_CLI_PATH", root.join("absent/codex.exe"))
            .args(["--exact", name, "--nocapture"])
            .output()?;
        ensure!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "isolated test failed: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }
    ensure!(env::var(CHILD)? == name, "fixture mismatch");
    let cwd = env::current_dir()?;
    let home = cwd.parent().context("fixture root")?.join("home");
    let p = Profile::discover()?;
    ensure!(
        p.user_files()
            .parent()
            .context("test user")?
            .canonicalize()?
            == home.canonicalize()?,
        "unexpected profile"
    );
    let dir = home.join("codex");
    ensure!(
        Path::new(&env::var_os("CODEX_HOME").context("test Codex")?).canonicalize()?
            == dir.canonicalize()?,
        "invalid test user"
    );
    fs::create_dir(p.user_files())?;
    fs::write(p.user_files().join("global-origin.txt"), b"synthetic-only")?;
    let mut hooks = json!({});
    for e in [
        "SessionStart",
        "UserPromptSubmit",
        "PostToolUse",
        "Stop",
        "Interrupt",
        "SessionEnd",
    ] {
        let mut commands =
            vec![json!({"type":"command","command":"synthetic-only hook codex --global"})];
        if matches!(e, "UserPromptSubmit" | "PostToolUse") {
            commands.push(json!({"type":"command","command":"synthetic-only hook codex --global --watch","async":true}));
        }
        hooks[e] = json!([{"hooks":commands}]);
    }
    fs::write(
        dir.join("hooks.json"),
        serde_json::to_vec(&json!({"hooks":hooks}))?,
    )?;
    case(&p, &cwd)
}

pub(in crate::health) fn project(
    profile: &Profile,
    root: &Path,
    role: &str,
) -> Result<(Store, Target, Peer)> {
    fs::create_dir(root)?;
    fs::create_dir(root.join(".git"))?;
    let db = Store::open(root)?;
    profile.enroll_project(&db.root)?;
    team::bootstrap(&db)?;
    let mut config = String::from("version=1\n[team]\nname='synthetic'\n");
    let mut peer = None;
    for name in ["ops", role] {
        let p = Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        };
        db.register(p, "active", "hook")?;
        db.conn.execute("INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token) VALUES(?,?,1,0,?)",
            params![name,p.to_string(),Uuid::new_v4().to_string()])?;
        config.push_str(&format!("[[members]]\nrole='{name}'\ntitle='{}'\nharness='codex'\nmode='existing'\ninstructions='fixture'\n",
            if name=="ops" {"ops"} else {"lead"}));
        peer = Some(p);
    }
    let team = team::write_config(&db.root, None, &config)?;
    db.conn.execute(
        "UPDATE hiai_team_runtime SET revision=?,spec=?,published_ms=1",
        params![Uuid::new_v4().to_string(), serde_json::to_string(&team)?],
    )?;
    let ops = resolve_target(profile, &db.root, "@ops")?;
    Ok((db, ops, peer.unwrap()))
}
