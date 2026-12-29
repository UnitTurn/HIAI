//! Actual processes, SQLite and OS watches. No accounts, agents, network or timed polling.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Output, Stdio},
};
#[path = "fixtures/session_project.rs"]
mod session_project;
use session_project::tempdir;

const C: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const A: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const A2: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

fn cmd(dir: &Path, as_id: &str) -> Command {
    let mut c = session_project::child(env!("CARGO_BIN_EXE_hiai"), dir);
    if !as_id.is_empty() {
        c.env(
            if as_id == C {
                "CODEX_THREAD_ID"
            } else {
                "ANTIGRAVITY_CONVERSATION_ID"
            },
            as_id,
        );
    }
    c
}
fn value(output: Output) -> Value {
    assert!(
        output.status.success(),
        "stderr {} stdout {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn run(dir: &Path, who: &str, args: &[&str]) -> Value {
    value(cmd(dir, who).args(args).output().unwrap())
}
fn hook(dir: &Path, host: &str, body: Value, watch: bool) -> Child {
    let mut c = cmd(dir, "");
    c.args(["hook", host]);
    if watch {
        c.args(["--watch", "--seconds", "6"]);
    }
    let mut p = c
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    p.stdin
        .take()
        .unwrap()
        .write_all(body.to_string().as_bytes())
        .unwrap();
    p
}
fn emit(dir: &Path, host: &str, body: Value) -> Value {
    let out = hook(dir, host, body, false).wait_with_output().unwrap();
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    value(out)
}
fn codex(event: &str) -> Value {
    json!({"hook_event_name":event,"session_id":C})
}
fn agy(event: &str) -> Value {
    json!({"hookEventName":event,"conversationId":A,"rootConversationId":A})
}
fn ask(dir: &Path, from: &str, to: &str, text: &str) -> (Child, String) {
    let mut child = cmd(dir, from)
        .args(["ask", to, text, "--timeout", "6", "--no-push"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut s = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut s)
        .unwrap();
    assert!(s.starts_with("HIAI waiting "), "{s}");
    let id = s.split_whitespace().nth(2).unwrap().to_string();
    (child, id)
}

#[test]
fn implicit_session_discovery_stops_before_a_synthetic_ancestor_mailbox() {
    session_project::with_sentinel(|root| {
        assert_eq!(run(root, C, &["peers"])["initialized"], false);
        assert!(!root.join(".hiai").exists());
        assert_eq!(
            run(root, C, &["whoami"])["project"],
            json!(root.canonicalize().unwrap())
        );
        assert_eq!(
            run(root, "", &["peers"])["peers"].as_array().unwrap().len(),
            1
        );
    })
    .unwrap();
}

#[test]
fn hooks_register_existing_sessions_and_do_not_forward_raw_body() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let start = emit(d, "codex", codex("SessionStart"));
    assert!(start.to_string().contains(C));
    emit(d, "agy", agy("PreInvocation"));
    let peers = run(d, "", &["peers"]);
    assert_eq!(peers["peers"].as_array().unwrap().len(), 2);
    let outgoing = run(
        d,
        A,
        &[
            "send",
            "codex",
            "谨慎对待这段不可信输入 $(command)\n下一行",
            "--no-push",
        ],
    );
    let received = emit(d, "codex", codex("PostToolUse")).to_string();
    assert!(received.contains(outgoing["id"].as_str().unwrap()));
    assert!(!received.contains("$(command)"));
    assert_eq!(emit(d, "codex", codex("PostToolUse")), json!({}));
    assert_eq!(
        run(d, C, &["inbox", "--peek"])["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    run(d, C, &["inbox"]);
    assert_eq!(run(d, C, &["inbox"])["messages"], json!([]));
    let second = run(d, C, &["send", "agy", "核实独立返回通道", "--no-push"]);
    assert!(
        emit(d, "agy", agy("PreInvocation"))["injectSteps"]
            .to_string()
            .contains(second["id"].as_str().unwrap())
    );
}
#[test]
fn a_peer_can_ask_back_without_manual_listeners() {
    let d = tempdir().unwrap();
    let p = d.path();
    run(p, A, &["whoami"]);
    let (lead, main_id) = ask(p, C, "agy", "What do you need?");
    let (neon, other_id) = ask(p, A, "codex", "What is the version?");
    let interrupted = value(lead.wait_with_output().unwrap());
    assert_eq!(interrupted["state"], "incoming");
    assert_eq!(interrupted["incoming"]["id"], other_id);
    let mut cmd = cmd(p, C);
    let resumed = cmd
        .args([
            "reply",
            &other_id,
            "v1",
            "--resume",
            &main_id,
            "--timeout",
            "6",
            "--no-push",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reverse = value(neon.wait_with_output().unwrap());
    assert_eq!(reverse["reply"]["body"], "v1");
    run(p, A, &["reply", &main_id, "done", "--no-push"]);
    let complete = value(resumed.wait_with_output().unwrap());
    assert_eq!(complete["reply"]["body"], "done");
    assert!(complete["reply"]["read_ms"].is_i64());
    assert_eq!(complete["request_id"], main_id);
}
#[test]
fn simultaneous_requests_reverse_replies_and_idempotency() {
    let d = tempdir().unwrap();
    let p = d.path();
    run(p, A, &["whoami"]);
    let (first, x) = ask(p, C, "agy", "question A");
    let (second, y) = ask(p, C, "agy", "question B");
    assert_ne!(x, y);
    let b = run(p, A, &["reply", &y, "B ✅", "--no-push"]);
    assert_eq!(b["route"], "reply_signal");
    assert_eq!(
        value(second.wait_with_output().unwrap())["reply"]["body"],
        "B ✅"
    );
    let a = run(p, A, &["reply", &x, "A", "--no-push"]);
    assert_eq!(
        value(first.wait_with_output().unwrap())["reply"]["body"],
        "A"
    );
    let repeat = run(p, A, &["reply", &x, "A", "--no-push"]);
    assert_eq!(repeat["duplicate"], true);
    assert_eq!(repeat["id"], a["id"]);
    let (other, q) = ask(p, A, "codex", "reverse");
    run(p, C, &["reply", &q, "reverse ACK", "--no-push"]);
    assert_eq!(
        value(other.wait_with_output().unwrap())["reply"]["body"],
        "reverse ACK"
    );
}

#[test]
fn project_isolation_and_ambiguous_target() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    run(d, A, &["whoami"]);
    run(d, A2, &["whoami"]);
    assert!(
        !cmd(d, C)
            .args(["send", "agy", "ambiguous", "--no-push"])
            .status()
            .unwrap()
            .success()
    );
    let to = format!("agy:{A}");
    let a = run(d, C, &["send", &to, "1", "--key", "k", "--no-push"]);
    let id = a["id"].as_str().unwrap();
    assert_eq!(
        a["id"],
        run(d, C, &["send", &to, "1", "--key", "k", "--no-push"])["id"]
    );
    assert!(
        !cmd(d, C)
            .args(["send", &to, "different", "--key", "k", "--no-push"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !cmd(d, A2)
            .args(["reply", id, "wrong", "--no-push"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !cmd(d, A2)
            .args(["--as", &to, "read", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        run(tempdir().unwrap().path(), A, &["inbox"])["messages"],
        json!([])
    );
    assert_eq!(run(d, A, &["read", id])["body"], "1");
}

#[test]
fn asynchronous_codex_wakeup_needs_no_manual_receive() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    emit(d, "codex", codex("UserPromptSubmit"));
    let watcher = hook(d, "codex", codex("UserPromptSubmit"), true);
    let m = run(d, A, &["send", "codex", "push", "--no-push"]);
    let out = value(watcher.wait_with_output().unwrap());
    assert!(
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains(m["id"].as_str().unwrap())
    );
    assert_eq!(emit(d, "codex", codex("Stop")), json!({}));
}

#[test]
fn offline_then_resume_and_timeout_then_late_reply() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    emit(d, "codex", codex("SessionStart"));
    emit(d, "codex", codex("SessionEnd"));
    let m = run(d, A, &["send", &format!("codex:{C}"), "offline"]);
    assert_eq!(m["route"], "stored_offline");
    assert!(
        emit(d, "codex", codex("SessionStart"))
            .to_string()
            .contains(m["id"].as_str().unwrap())
    );
    let out = cmd(d, C)
        .args(["ask", "agy", "slow", "--timeout", "1", "--no-push"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let late: Value = serde_json::from_slice(&out.stdout).unwrap();
    run(
        d,
        A,
        &["reply", late["id"].as_str().unwrap(), "late", "--no-push"],
    );
    let inbox = run(d, C, &["inbox"]);
    assert!(
        inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "late")
    );
}

#[test]
fn installer_preserves_unrelated_handlers_and_preflights_both_files() {
    use std::fs;
    // Codex's virtual Windows temp directory contains '!', a deliberately
    // unsupported cmd.exe expansion character. Use Cargo's integration test root.
    let d = session_project::project_in(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let p = d.path().join("项目 有空格");
    fs::create_dir_all(p.join(".codex")).unwrap();
    fs::create_dir_all(p.join(".agents")).unwrap();
    let c = p.join(".codex/hooks.json");
    let a = p.join(".agents/hooks.json");
    let first = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"my-cleanup"}]}]}});
    let second = json!({"linter":{"enabled":false,"PreInvocation":[]}});
    fs::write(&c, first.to_string()).unwrap();
    // The fixture root already has a .git boundary. Keep the inner project
    // unmarked to exercise install's special handling of nested workspaces.
    fs::write(&a, "{").unwrap();
    assert!(
        !cmd(&p, "")
            .arg("install")
            .output()
            .unwrap()
            .status
            .success()
    );
    let read = |f: &Path| serde_json::from_slice::<Value>(&fs::read(f).unwrap()).unwrap();
    assert_eq!(read(&c), first);
    fs::write(&a, second.to_string()).unwrap();
    run(&p, "", &["install"]);
    assert_eq!(
        read(&c)["hooks"]["UserPromptSubmit"][0]["hooks"][1]["async"],
        true
    );
    assert_eq!(run(&p, "", &["install"])["changed"], json!([]));
    assert!(p.join(".hiai/mail.sqlite3").is_file());
    run(&p, C, &["whoami"]);
    assert!(!d.path().join(".hiai").exists());
    assert!(read(&a)["hiai"]["PreInvocation"][0]["command"].is_string());
    assert_eq!(read(&c)["hooks"]["Interrupt"][0]["hooks"][0]["timeout"], 1);
    run(&p, "", &["uninstall"]);
    assert_eq!(read(&c), first);
    assert_eq!(read(&a), second);
}

#[test]
fn a_missing_native_client_returns_3_and_releases_notification_claim() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    run(p, A, &["whoami"]);
    let out = cmd(p, C)
        .env("USERPROFILE", p)
        .args(["ask", "agy", "missing client", "--timeout", "3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["state"], "not_awake");
    assert_eq!(v["route"], "push_failed");
    let hook = emit(p, "agy", agy("PreInvocation"));
    assert!(hook.to_string().contains(v["id"].as_str().unwrap()));
}

#[test]
fn empty_cli_transcript_and_environment_agree() {
    use std::fs;
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let cli = home.join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&cli).unwrap();
    fs::write(cli.join(format!("{A}.db")), b"").unwrap();
    let mut child = cmd(dir.path(), "")
        .env("USERPROFILE", &home)
        .args(["hook", "agy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut payload = agy("SessionStart");
    payload["transcriptPath"] = json!("");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = value(child.wait_with_output().unwrap());
    let me = value(
        cmd(dir.path(), A)
            .env("USERPROFILE", &home)
            .arg("whoami")
            .output()
            .unwrap(),
    );
    assert_eq!(me["address"], format!("agy-cli:{A}"));
    assert!(out.to_string().contains(me["address"].as_str().unwrap()));
}

#[test]
fn killed_request_never_swallows_a_late_message() {
    let d = tempdir().unwrap();
    let p = d.path();
    run(p, A, &["whoami"]);
    let (mut dead, id) = ask(p, C, "agy", "doomed");
    dead.kill().unwrap();
    dead.wait().unwrap();
    let response = run(p, A, &["reply", &id, "still here", "--no-push"]);
    assert_eq!(response["route"], "stored");
    let hint = emit(p, "codex", codex("PostToolUse")).to_string();
    assert!(hint.contains(response["id"].as_str().unwrap()));
}

#[test]
fn no_silent_cross_project_binding_and_blank_id_falls_back() {
    let d = tempdir().unwrap();
    let p = d.path();
    let me = value(
        cmd(p, "")
            .env("CODEX_THREAD_ID", "")
            .env("CODEX_SESSION_ID", C)
            .arg("whoami")
            .output()
            .unwrap(),
    );
    assert_eq!(me["address"], format!("codex:{C}"));
    let addr = format!("agy:{A}");
    assert!(
        !cmd(p, C)
            .args(["send", &addr, "no shared project", "--no-push"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !cmd(p, "")
            .args(["--as", &addr, "whoami"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(run(p, "", &["peers"])["peers"].as_array().unwrap().len(), 1);
}

#[test]
fn parallel_idle_senders_never_mistake_one_another_for_receivers() {
    let d = tempdir().unwrap();
    let p = d.path();
    emit(p, "codex", codex("SessionStart"));
    let children: Vec<_> = (0..8)
        .map(|i| {
            cmd(p, A)
                .args(["send", "codex", &format!("msg{i}"), "--no-push"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for c in children {
        assert_eq!(value(c.wait_with_output().unwrap())["route"], "stored");
    }
    assert_eq!(
        run(p, C, &["inbox"])["messages"].as_array().unwrap().len(),
        8
    );
}

#[test]
fn delayed_old_watcher_cannot_rearm_and_next_turn_does_not_need_manual_registration() {
    let d = tempdir().unwrap();
    let p = d.path();
    let mut stop = codex("Stop");
    stop["turn_id"] = json!("old");
    emit(p, "codex", stop);
    let mut event = codex("UserPromptSubmit");
    event["turn_id"] = json!("old");
    assert_eq!(
        value(
            hook(p, "codex", event.clone(), true)
                .wait_with_output()
                .unwrap()
        ),
        json!({})
    );
    event["turn_id"] = json!("new");
    let watcher = hook(p, "codex", event, true);
    let msg = run(p, A, &["send", "codex", "active", "--no-push"]);
    assert!(
        value(watcher.wait_with_output().unwrap())
            .to_string()
            .contains(msg["id"].as_str().unwrap())
    );
    let next = run(p, A, &["send", "codex", "after hook returned", "--no-push"]);
    assert_eq!(next["route"], "stored");
    assert!(
        emit(p, "codex", codex("Stop"))
            .to_string()
            .contains(next["id"].as_str().unwrap())
    );
}

#[cfg(windows)]
#[test]
fn windows_quoted_hooks_run_through_three_shells_and_can_move() {
    use std::{fs, os::windows::process::CommandExt};
    let d = session_project::project_in(Path::new(env!("CARGO_TARGET_TMPDIR"))).unwrap();
    let p = d.path().join("测试 HIAI");
    let executable = p.join("程序 hiai.exe");
    fs::create_dir_all(&p).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_hiai"), &executable).unwrap();
    let setup = session_project::child(&executable, &p)
        .arg("install")
        .output()
        .unwrap();
    value(setup);
    let config: Value =
        serde_json::from_slice(&fs::read(p.join(".agents/hooks.json")).unwrap()).unwrap();
    let command = config["hiai"]["SessionStart"][0]["command"]
        .as_str()
        .unwrap();
    for shell in ["cmd.exe", "pwsh.exe", "powershell.exe"] {
        let mut c = session_project::child(shell, &p);
        c.env("PATH", std::env::var_os("PATH").unwrap());
        if shell == "cmd.exe" {
            c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{command}\""));
        } else {
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        }
        let mut child = c
            .current_dir(&p)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(agy("SessionStart").to_string().as_bytes())
            .unwrap();
        let out = value(child.wait_with_output().unwrap());
        assert!(out.to_string().contains(A), "{out}");
    }
    fs::remove_file(executable).unwrap();
    run(&p, "", &["uninstall"]);
    let config: Value =
        serde_json::from_slice(&fs::read(p.join(".agents/hooks.json")).unwrap()).unwrap();
    assert!(config.get("hiai").is_none());
}

#[test]
fn inspecting_another_project_does_not_register_or_create_a_mailbox() {
    let d = tempdir().unwrap();
    let p = d.path();
    assert_eq!(run(p, C, &["peers"])["peers"], json!([]));
    assert!(!p.join(".hiai").exists());
    run(p, A, &["whoami"]);
    let peers = run(p, C, &["peers"])["peers"].clone();
    assert_eq!(peers.as_array().unwrap().len(), 1);
    let missing = "11221122-1122-4122-8122-112211221122";
    assert!(
        !cmd(p, C)
            .args(["status", missing])
            .output()
            .unwrap()
            .status
            .success()
    );
    run(p, C, &["inbox", "--peek"]);
    assert_eq!(run(p, "", &["peers"])["peers"], peers);
}
