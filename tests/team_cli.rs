//! CLI acceptance that never contacts a provider.
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
    cmd.current_dir(path);
    for k in [
        "HIAI_MANAGED_SESSION",
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "AGY_CONVERSATION_ID",
        "ANTIGRAVITY_SESSION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_AGENT_ID",
        "GEMINI_CONVERSATION_ID",
    ] {
        cmd.env_remove(k);
    }
    cmd
}
fn check(o: Output) -> Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn initialize_preview_and_validate_without_spawning_or_writing_an_inbox() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    check(cli(p).args(["team", "init"]).output().unwrap());
    assert!(
        !cli(p)
            .args(["team", "init"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let file = p.join("team.toml");
    let saved = fs::read_to_string(&file).unwrap();
    let preview = check(cli(p).args(["team", "up", "--dry-run"]).output().unwrap());
    assert_eq!(preview["members"].as_array().unwrap().len(), 3);
    assert_eq!(
        check(cli(p).args(["team", "check"]).output().unwrap()),
        preview
    );
    assert_eq!(
        check(cli(p).args(["team", "status"]).output().unwrap())["state"],
        "draft"
    );
    assert!(!p.join(".hiai").exists());
    fs::write(file, saved.replace("role = \"dev\"", "role = \"LEAD\"")).unwrap();
    assert!(
        !cli(p)
            .args(["team", "up", "--dry-run"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!p.join(".hiai").exists());
}

#[test]
fn managed_environment_cannot_operate_cli_or_claim_notifications() {
    let tmp = tempfile::tempdir().unwrap();
    for args in [
        vec!["team", "init"],
        vec!["team", "down"],
        vec!["whoami"],
        vec!["send", "@dev", "test"],
        vec!["ui", "--no-open"],
    ] {
        let result = cli(tmp.path())
            .env("HIAI_MANAGED_SESSION", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("托管进程"));
    }
    let hook = cli(tmp.path())
        .env("HIAI_MANAGED_SESSION", "1")
        .args(["hook", "codex"])
        .output()
        .unwrap();
    assert_eq!(check(hook), serde_json::json!({}));
    assert!(!tmp.path().join("team.toml").exists());
    assert!(!tmp.path().join(".hiai").exists());
}
