//! All projects, host IDs and data in this test are synthetic. No vendor app,
//! model, personal mailbox, global hook or service is required.
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

const A: &str = "b2000000-eeee-4bbb-bbbb-000000000001";
const C: &str = "c2000000-eeee-4ccc-bbbb-000000000002";
const OTHER: &str = "d2000000-eeee-4ddd-bbbb-000000000003";

fn cli(root: &Path, agy: bool, codex: bool) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hiai"));
    c.current_dir(root)
        .env("USERPROFILE", root)
        .env("HOME", root);
    for k in [
        "AGY_CONVERSATION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_SESSION_ID",
        "ANTIGRAVITY_AGENT_ID",
        "GEMINI_CONVERSATION_ID",
        "ANTIGRAVITY_PARENT_CONVERSATION_ID",
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "HIAI_MANAGED_SESSION",
        "HIAI_DESKTOP_CREATOR",
    ] {
        c.env_remove(k);
    }
    if agy {
        c.env("ANTIGRAVITY_CONVERSATION_ID", A);
    }
    if codex {
        c.env("CODEX_THREAD_ID", C).env("CODEX_SESSION_ID", C);
    }
    c
}

fn ok(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn denied(out: Output) {
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private"));
}

fn event(root: &Path, kind: &str) -> Value {
    let mut p = cli(root, true, true)
        .args(["hook", "agy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let event = json!({"hookEventName":kind,"conversationId":A,"rootConversationId":A,
        "transcriptPath":"mock/.gemini/antigravity/brain/placeholder"});
    p.stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    let out = p.wait_with_output().unwrap();
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    ok(out)
}

fn mail(root: &Path) -> String {
    let sent = ok(cli(root, false, true)
        .args([
            "send",
            &format!("agy:{A}"),
            "private test mail",
            "--no-push",
        ])
        .output()
        .unwrap());
    sent["id"].as_str().unwrap().to_owned()
}

fn both(root: &Path) -> Command {
    let mut c = cli(root, true, true);
    c.arg("--project")
        .arg(root)
        .args(["--as", &format!("agy:{A}")]);
    c
}

#[test]
fn mixed_environment_without_provenance_does_not_claim_mail_or_register() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    denied(both(root).args(["inbox"]).output().unwrap());
    assert!(!root.join(".hiai").exists());
    event(root, "SessionStart");
    let id = mail(root);
    assert!(event(root, "PreInvocation").to_string().contains(&id));
    // A real, active hook and the exact request do not suffice outside the desktop.
    denied(both(root).args(["read", &id]).output().unwrap());
    denied(both(root).args(["inbox", "--peek"]).output().unwrap());
    denied(
        both(root)
            .args(["reply", &id, "bad", "--no-push"])
            .output()
            .unwrap(),
    );
    denied(cli(root, true, true).args(["read", &id]).output().unwrap());
    denied(
        cli(root, false, true)
            .args(["--as", &format!("agy:{A}"), "read", &id])
            .output()
            .unwrap(),
    );
    assert_eq!(
        ok(cli(root, true, false)
            .args(["inbox", "--peek"])
            .output()
            .unwrap())["messages"][0]["id"],
        id
    );
    let p = root;
    for args in [
        &["--as", &format!("codex:{C}"), "read", &id],
        &["--as", &format!("agy:{OTHER}"), "read", &id],
        &["--as", &format!("agy-cli:{A}"), "read", &id],
    ] {
        denied(
            cli(p, true, true)
                .arg("--project")
                .arg(p)
                .args(args)
                .output()
                .unwrap(),
        );
    }
    denied(
        cli(p, true, true)
            .arg("--project")
            .arg(p)
            .args(["read", &id])
            .output()
            .unwrap(),
    );
    denied(
        cli(p, true, true)
            .args(["--as", &format!("agy:{A}"), "read", &id])
            .output()
            .unwrap(),
    );
    denied(
        both(p)
            .env("AGY_CONVERSATION_ID", OTHER)
            .args(["read", &id])
            .output()
            .unwrap(),
    );
    denied(
        both(p)
            .env("ANTIGRAVITY_PARENT_CONVERSATION_ID", OTHER)
            .args(["read", &id])
            .output()
            .unwrap(),
    );
    denied(
        both(p)
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env("ANTIGRAVITY_AGENT_ID", A)
            .args(["read", &id])
            .output()
            .unwrap(),
    );
    denied(
        both(p)
            .env("HIAI_MANAGED_SESSION", "1")
            .args(["read", &id])
            .output()
            .unwrap(),
    );
    denied(both(p).args(["inbox", "--all"]).output().unwrap());
    denied(
        both(p)
            .args(["send", "codex", "no", "--no-push"])
            .output()
            .unwrap(),
    );
    denied(both(p).args(["whoami"]).output().unwrap());
    let status = ok(cli(root, false, true)
        .args(["status", &id])
        .output()
        .unwrap());
    assert!(status["read_ms"].is_null() && status["reply_id"].is_null());
    assert_eq!(
        ok(cli(root, false, false).arg("peers").output().unwrap())["peers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

// The test harness in a disposable USERPROFILE is NOT an installed desktop,
// even if its relative path and all advertised identity fields are correct.
#[cfg(windows)]
#[test]
fn redirected_profile_is_not_desktop_authority() {
    let tmp = tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    if exe.file_name().unwrap() == "language_server.exe" {
        let dir = std::env::current_dir().unwrap();
        assert_eq!(
            exe.canonicalize().unwrap(),
            dir.join("AppData/Local/Programs/antigravity/resources/bin/language_server.exe")
                .canonicalize()
                .unwrap()
        );
        event(&dir, "PreInvocation");
        let id = mail(&dir);
        let out = both(&dir).args(["read", &id]).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stderr).contains("无法确认命令由 AGY 桌面服务发起"));
        denied(out);
        return;
    }
    let dir = tmp.path().join("双宿主 空间");
    let mock = dir.join("AppData/Local/Programs/antigravity/resources/bin/language_server.exe");
    std::fs::create_dir_all(mock.parent().unwrap()).unwrap();
    std::fs::copy(exe, &mock).unwrap();
    let out = Command::new(&mock)
        .current_dir(&dir)
        .args([
            "--exact",
            "redirected_profile_is_not_desktop_authority",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
