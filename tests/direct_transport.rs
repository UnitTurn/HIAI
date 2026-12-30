//! End-to-end tests use only a private enrolled project, plain synthetic
//! identities and a locally compiled CLI fixture. Never run an installed host.
#[path = "coord_support/mod.rs"]
mod fixture;
use fixture::{LEAD, Lab, OTHER, OWNER};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tungstenite::Message;
use uuid::Uuid;

fn synthetic_cli(lab: &Lab) -> PathBuf {
    let exe = lab.home.join("codex.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/direct_transport/proxy.rs");
    let mut build = Command::new("rustc");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        build.creation_flags(0x08000000);
    }
    let out = build
        .current_dir(&lab.home)
        .args(["--edition", "2024"])
        .arg(source)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}
fn hook(lab: &Lab, event: &str, prompt: &str) -> String {
    let v = Lab::decode(lab.pipe(
        None,
        &["hook", "codex"],
        json!({
            "cwd":lab.root,"session_id":lab.ids[1],"hook_event_name":event,"prompt":prompt
        }),
    ));
    v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}
fn cues(lab: &Lab) -> Vec<String> {
    fs::read_dir(&lab.home)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().starts_with("cue-"))
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect()
}

// Exercise the actual global routing entry point, from an unrelated fixture
// directory. Only the synthetic callback's cwd can select the mailbox.
fn global_hook(lab: &Lab, payload: Value) -> String {
    let env = lab.command(None);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hiai"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .env_clear()
        .envs(env.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
        .current_dir(&lab.home)
        .args(["hook", "codex", "--global"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.stderr.is_empty(),
        "hook diagnostics must not contain user inputs"
    );
    let v = Lab::decode(out);
    let body = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(
        body.len() <= 7168,
        "global hook returned {} UTF-8 bytes",
        body.len()
    );
    body.to_owned()
}

#[test]
fn direct_transport_global_ask_expands_once_only_after_exact_queue_echo() {
    let lab = Lab::new();
    let exe = synthetic_cli(&lab);
    hook(&lab, "Stop", "");
    let mut ask = lab
        .command(LEAD)
        .env("CODEX_APP_RUNTIME_CLI_PATH", exe)
        .env("HIAI_DELIVERY_DIAGNOSTICS", "1")
        .args(["ask", "@worker", "-", "--timeout", "30", "--key", "one-ask"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    ask.stdin
        .take()
        .unwrap()
        .write_all("private-body-问".as_bytes())
        .unwrap();
    let mut stages = Vec::new();
    let mut id = None;
    for line in BufReader::new(ask.stderr.take().unwrap()).lines() {
        let s = line.unwrap();
        assert!(!s.contains("private-body") && !s.contains("synthetic-only-proxy-error"));
        if let Some(step) = s.strip_prefix("HIAI_DIRECT ") {
            stages.push(step.to_owned())
        }
        if let Some(status) = s.strip_prefix("HIAI waiting ") {
            id = Some(
                Uuid::parse_str(status.split_whitespace().next().unwrap())
                    .unwrap()
                    .to_string(),
            );
            break;
        }
    }
    assert!(stages.iter().any(|s| s == "proxy_upgrade"));
    assert!(!stages.iter().any(|s| s == "initialize"));
    assert_eq!(stages.last().unwrap(), "legacy_reference");
    let id = id.unwrap();
    let batch = cues(&lab);
    assert_eq!(batch.len(), 1);
    let cue = &batch[0];
    assert!(cue.contains(&id) && cue.contains("跳过 read") && !cue.contains("private-body"));
    let status = || lab.call(LEAD, &["status", &id]);
    assert_eq!(status()["delivery"]["mode"], "reference");
    let event = json!({"cwd":lab.root,"session_id":lab.ids[1],"hook_event_name":"UserPromptSubmit","turn_id":"echo"});
    let call = |args: Value| {
        let mut v = event.clone();
        v.as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        global_hook(&lab, v)
    };
    for wrong in [
        json!({}),
        json!({"prompt":null}),
        json!({"prompt":"ordinary input"}),
        json!({"prompt":format!("quoted {cue}")}),
        json!({"userPrompt":cue}),
        json!({"prompt":cue,"agent_id":"sub"}),
        json!({"prompt":cue,"session_id":lab.ids[2]}),
        json!({"prompt":cue,"cwd":lab.home}),
        json!({"prompt":cue,"hook_event_name":"PostToolUse"}),
    ] {
        assert!(!call(wrong).contains("private-body"));
    }
    assert!(status()["read_ms"].is_null());
    let text = call(json!({"prompt":cue}));
    assert_eq!(text.matches("private-body-问").count(), 1);
    assert!(text.contains(&format!("reply {id} -")));
    assert_eq!(status()["delivery"]["mode"], "direct");
    assert!(status()["read_ms"].is_null());
    assert!(!call(json!({"prompt":cue})).contains("private-body"));
    let reply = lab.call(OWNER, &["reply", &id, "one-answer"]);
    let result = Lab::decode(ask.wait_with_output().unwrap());
    assert_eq!(result["state"], "replied");
    assert_eq!(result["reply"]["id"], reply["id"]);
    assert!(status()["read_ms"].is_number());
    assert_eq!(cues(&lab).len(), 1);
}

#[test]
fn direct_transport_global_budget_includes_role_and_no_partial_json() {
    let lab = Lab::new();
    let submit = || {
        global_hook(
            &lab,
            json!({"cwd":lab.root,"session_id":lab.ids[1],"turn_id":"budget","hook_event_name":"UserPromptSubmit","prompt":"regular input"}),
        )
    };
    assert!(submit().contains("whoami"));
    let mut ids = vec![];
    for _ in 0..16 {
        let out = lab.call(
            LEAD,
            &["send", "@worker", &"🌿中文".repeat(240), "--no-push"],
        );
        ids.push(out["id"].clone());
    }
    let text = submit();
    assert!(text.len() <= 7168);
    println!("16-item global hook returned {} UTF-8 bytes", text.len());
    let items: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    let entries = items.as_array().unwrap();
    assert_eq!(entries.len(), ids.len());
    for (item, id) in entries.iter().zip(ids) {
        assert_eq!(item["id"], id)
    }
    assert!(entries.iter().any(|item| item["truncated"] == true));
    assert!(!submit().contains("🌿"));
}

#[test]
fn direct_transport_hook_stop_keeps_overflow_references_in_the_same_budget() {
    let lab = Lab::new();
    let mut ids = Vec::new();
    for i in 0..17 {
        let text = if i < 16 {
            "🌿中文".repeat(160)
        } else {
            "tail-must-not-expand".to_owned()
        };
        let sent = lab.call(LEAD, &["send", "@worker", &text, "--no-push"]);
        ids.push(sent["id"].as_str().unwrap().to_owned());
    }
    let stop = || {
        Lab::decode(lab.pipe(
            None,
            &["hook", "codex"],
            json!({
                "cwd":lab.root,"session_id":lab.ids[1],"hook_event_name":"Stop"
            }),
        ))
    };
    let first = stop();
    assert_eq!(first["decision"], "block");
    let body = first["reason"].as_str().unwrap();
    assert!(body.len() <= 7168);
    println!("17-item Stop returned {} UTF-8 bytes", body.len());
    let items: Value = serde_json::from_str(body.lines().last().unwrap()).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 16);
    for (entry, id) in items.as_array().unwrap().iter().zip(&ids[..16]) {
        assert_eq!(entry["id"], *id);
    }
    assert!(body.contains(&format!("inbox --only '{}'", ids[16])));
    assert!(!body.contains("tail-must-not-expand"));
    assert_eq!(stop(), json!({}));
    let tail = lab.call(LEAD, &["status", &ids[16]]);
    assert_eq!(tail["delivery"]["mode"], "reference");
    assert_eq!(tail["delivery"]["batch_size"], 1);
    assert!(tail["read_ms"].is_null());
}

#[test]
fn direct_transport_hook_batches_are_ordered_and_individually_actionable() {
    let lab = Lab::new();
    let mut ids = vec![];
    for i in 0..17 {
        let message = lab.call(
            LEAD,
            &[
                "send",
                "@worker",
                &format!("private-body-{i} 🌿"),
                "--no-push",
            ],
        );
        assert_eq!(message["route"], "stored");
        ids.push(message["id"].as_str().unwrap().to_owned());
    }
    let silent = lab.call(LEAD, &["send", "@worker", "hidden-sample", "--silent"]);
    let first = hook(&lab, "PostToolUse", "");
    let second = hook(&lab, "PostToolUse", "");
    assert!(!first.contains("hidden-sample") && !second.contains("hidden-sample"));
    let mut rest = first.as_str();
    for id in &ids[..16] {
        rest = rest.split_once(id).unwrap().1;
        assert!(!second.contains(id));
    }
    assert!(!first.contains(&ids[16]) && second.contains(&ids[16]));
    assert!(first.len() <= 7168 && first.contains("private-body-0 🌿"));
    assert!(hook(&lab, "PostToolUse", "").is_empty());
    let status = lab.call(LEAD, &["status", &ids[0]]);
    assert_eq!(status["delivery"]["batch_size"], 16);
    assert_eq!(status["delivery"]["mode"], "direct");
    assert!(status["read_ms"].is_null());
    assert!(
        lab.call(LEAD, &["status", silent["id"].as_str().unwrap()])
            .get("delivery")
            .is_none()
    );
    for actor in [LEAD, OTHER, None] {
        assert!(
            !lab.command(actor)
                .args(["ack", &ids[0]])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert!(
        !lab.command(None)
            .args(["--as", &format!("codex:{}", lab.ids[1]), "ack", &ids[0]])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !lab.command(None)
            .args([
                "--as",
                &format!("codex:{}", lab.ids[1]),
                "reply",
                &ids[0],
                "forged",
                "--no-push"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    let ack = lab.call(OWNER, &["ack", &ids[0]]);
    assert!(ack.get("body").is_none() && ack["read_ms"].is_number());
    let dup = lab.call(OWNER, &["ack", &ids[0]]);
    assert_eq!(dup["read_ms"], ack["read_ms"]);
    assert_eq!(dup["duplicate"], true);
    let reply = lab.call(OWNER, &["reply", &ids[1], "answer", "--no-push"]);
    let delivered = lab.call(LEAD, &["status", &ids[1]]);
    assert!(delivered["read_ms"].is_number());
    assert_eq!(delivered["reply_id"], reply["id"]);
    let batch = lab.call(OWNER, &["inbox", "--only", &ids[..3].join(",")]);
    assert_eq!(batch["messages"].as_array().unwrap().len(), 1);
    assert_eq!(batch["messages"][0]["id"], ids[2]);
    let task = lab.working();
    let child = lab.call(
        OWNER,
        &[
            "task",
            "delegate",
            &task,
            "@other",
            "synthetic-subtask",
            "--criteria",
            "proof",
            "-v",
            "2",
            "-k",
            "sub",
        ],
    );
    let submit = json!({"hook_event_name":"PostToolUse","session_id":lab.ids[2],"cwd":lab.root});
    let summary = Lab::decode(lab.pipe(None, &["hook", "codex"], submit)).to_string();
    assert!(
        summary.contains("prefetch")
            && summary.contains(child["task"]["id"].as_str().unwrap())
            && summary.contains("synthetic-subtask")
    );
}

#[test]
fn direct_transport_legacy_queue_merges_concurrent_cli_and_only_exact_marker_expands() {
    const SENDERS: usize = 8;
    let lab = Lab::new();
    let exe = synthetic_cli(&lab);
    hook(&lab, "Stop", "");
    // Create the real snapshot table through the normal CLI, on another
    // destination. Observe committed ready/claim transitions in this lab
    // only, without writing back to the product tables or delaying a claim.
    let control = lab.call(LEAD, &["send", "@other", "fixture-control", "--no-push"]);
    assert_eq!(control["route"], "stored");
    let db = lab.db();
    db.execute_batch(
        "CREATE TABLE fixture_ready_log(message_id TEXT NOT NULL, ready_ms INTEGER NOT NULL);
         CREATE TRIGGER fixture_observe_ready AFTER UPDATE OF ready_ms ON hiai_direct_targets
         WHEN NEW.ready_ms IS NOT NULL
         BEGIN
           INSERT INTO fixture_ready_log VALUES(NEW.message_id,NEW.ready_ms);
         END;",
    )
    .unwrap();
    let send = |i: usize| {
        let mut cmd = lab.command(LEAD);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .env("CODEX_APP_RUNTIME_CLI_PATH", &exe)
            .args(["send", "@worker", "-", "--key", &format!("one-{i}")])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(format!("private-body-{i}").as_bytes())
            .unwrap();
        (child, input)
    };
    // Every real sender reads to EOF. Keep all eight pipes open until every
    // process exists. On Windows a pipe flush also waits for the reader to
    // consume the bytes, so process startup cannot consume the batch window.
    let (mut jobs, inputs): (Vec<_>, Vec<_>) = (0..SENDERS).map(send).unzip();
    #[cfg(windows)]
    for input in &inputs {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;
        // SAFETY: this process owns the live, writable stdin pipe until EOF.
        assert_ne!(
            unsafe { FlushFileBuffers(input.as_raw_handle()) },
            0,
            "{}",
            std::io::Error::last_os_error()
        );
    }
    assert!(jobs.iter_mut().all(|c| c.try_wait().unwrap().is_none()));
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM fixture_ready_log", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(cues(&lab).is_empty());
    let release = Instant::now();
    drop(inputs);
    let release_us = release.elapsed().as_micros();
    let ids = jobs
        .into_iter()
        .map(|p| {
            Lab::decode(p.wait_with_output().unwrap())["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), SENDERS);
    let (retry, input) = send(0);
    drop(input);
    let replay = Lab::decode(retry.wait_with_output().unwrap());
    assert_eq!(replay["id"], ids[0]);
    assert_eq!(replay["duplicate"], true);
    let refs = cues(&lab);
    let mut ready = HashSet::new();
    let mut claimed = HashSet::new();
    let mut peak = 0;
    let mut times = Vec::new();
    let mut query = db
        .prepare("SELECT message_id,ready_ms FROM fixture_ready_log ORDER BY rowid")
        .unwrap();
    for row in query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
    {
        let (id, ms) = row.unwrap();
        assert!(ids.contains(&id));
        if ms > 0 {
            assert!(!claimed.contains(&id) && ready.insert(id));
            times.push(ms);
            peak = peak.max(ready.len());
        } else {
            assert_eq!(ms, 0);
            assert!(ready.remove(&id) && claimed.insert(id));
        }
    }
    drop(query);
    assert!(ready.is_empty());
    assert_eq!(claimed.len(), SENDERS);
    let span = times.iter().max().unwrap() - times.iter().min().unwrap();
    println!(
        "{} senders, EOF release {release_us} us, ready span {span} ms, peak ready {peak}, {} ID-only queue submissions",
        ids.len(),
        refs.len()
    );
    assert!(peak >= 2, "no overlap of real ready/claim intervals");
    assert!(
        !refs.is_empty() && refs.len() < ids.len(),
        "no native merging, queue calls {}",
        refs.len()
    );
    for id in &ids {
        assert_eq!(refs.iter().filter(|cue| cue.contains(id)).count(), 1);
    }
    let mut seen = Vec::new();
    let mut pair = None;
    for cue in refs {
        assert!(!cue.contains(control["id"].as_str().unwrap()));
        assert!(!cue.contains("private-body"));
        assert!(!hook(&lab, "UserPromptSubmit", &format!("{cue} extra")).contains("private-body"));
        let packet = hook(&lab, "UserPromptSubmit", &cue);
        let batch = ids
            .iter()
            .filter(|id| cue.contains(*id))
            .collect::<Vec<_>>();
        if batch.len() >= 2 && pair.is_none() {
            pair = Some((batch[0], batch[1]));
        }
        for (i, id) in ids.iter().enumerate().filter(|(_, id)| cue.contains(*id)) {
            assert!(packet.contains(id) && packet.contains(&format!("private-body-{i}")));
            assert!(!seen.contains(id));
            seen.push(id.clone());
        }
        assert!(!hook(&lab, "UserPromptSubmit", &cue).contains("private-body"));
    }
    assert_eq!(seen.len(), ids.len());
    let (a, b) = pair.expect("expected two IDs sharing one submitted queue item");
    let first = lab.call(LEAD, &["status", a]);
    assert_eq!(first["delivery"]["mode"], "direct");
    assert!(first["delivery"]["batch_size"].as_u64().unwrap() >= 2);
    assert!(first["read_ms"].is_null());
    let signed = lab.call(OWNER, &["ack", a]);
    assert_eq!(signed["duplicate"], false);
    assert!(signed["read_ms"].is_number());
    assert_eq!(lab.call(LEAD, &["status", a])["read_ms"], signed["read_ms"]);
    assert!(lab.call(LEAD, &["status", b])["read_ms"].is_null());
    let reply = lab.call(OWNER, &["reply", b, "fixture-answer", "--no-push"]);
    let answered = lab.call(LEAD, &["status", b]);
    assert!(answered["read_ms"].is_number());
    assert_eq!(answered["reply_id"], reply["id"]);
    let old = ids.iter().find(|id| *id != a && *id != b).unwrap();
    assert!(lab.call(LEAD, &["status", old])["read_ms"].is_null());
    lab.rebind("worker");
    assert!(
        !lab.command(OWNER)
            .args(["ack", old])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !lab.command(OWNER)
            .args(["reply", old, "stale", "--no-push"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(lab.call(LEAD, &["status", old])["read_ms"].is_null());
}

// A one-use in-process WebSocket test peer stands in for the native
// app-server. Only the synthetic CLI fixture talks to it over loopback.
fn proxy(lab: &Lab, exe: &Path, key: &str, lose: bool, prior: Option<&str>) -> Value {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = lab
        .command(LEAD)
        .env("HIAI_DELIVERY_DIAGNOSTICS", if lose { "0" } else { "1" })
        .env("CODEX_APP_RUNTIME_CLI_PATH", exe)
        .env(
            "HIAI_TEST_PIPE_PORT",
            listener.local_addr().unwrap().port().to_string(),
        )
        .args(["send", "@worker", "private-body-🌿", "--key", key])
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    let stream = loop {
        if let Ok((s, _)) = listener.accept() {
            break s;
        }
        assert!(
            child.try_wait().unwrap().is_none() && Instant::now() < end,
            "missing synthetic proxy"
        );
        thread::sleep(Duration::from_millis(10));
    };
    drop(listener);
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut ws = tungstenite::accept(stream).unwrap();
    let mut methods = vec!["initialize", "initialized", "thread/read"];
    if prior.is_some() {
        methods.extend(["thread/turns/list", "turn/steer"])
    } else {
        methods.push("thread/queue/add")
    }
    for method in methods {
        let req: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(req["method"], method);
        let p = &req["params"];
        let result = match method {
            "initialize" => json!({"userAgent":"fixture"}),
            "initialized" => continue,
            "thread/read" => {
                assert_eq!(p["threadId"], lab.ids[1]);
                assert_eq!(p["includeTurns"], false);
                let status = if prior.is_some() {
                    json!({"type":"active","activeFlags":[]})
                } else {
                    json!({"type":"idle"})
                };
                json!({"thread":{"id":lab.ids[1],"cwd":lab.root,"source":"vscode","threadSource":"user",
                    "status":status,"canAcceptDirectInput":true,"ephemeral":false}})
            }
            "thread/turns/list" => {
                json!({"data":[{"id":"turn-fixture","status":"inProgress","itemsView":"notLoaded"}]})
            }
            "turn/steer" => {
                let text = p["input"][0]["text"].as_str().unwrap();
                assert!(
                    text.contains("private-body-🌿")
                        && text.contains(prior.unwrap())
                        && text.contains("earlier-message")
                );
                assert_eq!(p["expectedTurnId"], "turn-fixture");
                json!({"turnId":"turn-fixture","threadId":lab.ids[1]})
            }
            _ => {
                assert_eq!(p["threadId"], lab.ids[1]);
                assert!(Uuid::parse_str(p["clientUserMessageId"].as_str().unwrap()).is_ok());
                assert!(
                    p["input"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("private-body-🌿")
                );
                if lose {
                    break;
                }
                json!({"queuedSubmission":{"id":Uuid::new_v4(),"clientUserMessageId":p["clientUserMessageId"],"input":p["input"]}})
            }
        };
        ws.send(Message::text(
            json!({"id":req["id"],"result":result}).to_string(),
        ))
        .unwrap();
    }
    drop(ws);
    let output = child.wait_with_output().unwrap();
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    if lose {
        assert!(!diagnostics.contains("HIAI_DIRECT"));
    } else {
        assert!(diagnostics.contains("HIAI_DIRECT accepted"));
        assert!(diagnostics.contains(if prior.is_some() {
            "HIAI_DIRECT turn_steer"
        } else {
            "HIAI_DIRECT queue_confirmed"
        }));
        assert!(diagnostics.lines().all(|line| {
            line.strip_prefix("HIAI_DIRECT ")
                .is_some_and(|stage| stage.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        }));
    }
    assert_eq!(
        output.status.code(),
        Some(if lose { 3 } else { 0 }),
        "proxy case {key} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn direct_transport_real_proxy_pipe_and_lost_receipt_never_falls_back() {
    let lab = Lab::new();
    let exe = synthetic_cli(&lab);
    hook(&lab, "Stop", "");
    let ok = proxy(&lab, &exe, "reliable", false, None);
    assert_eq!(ok["route"], "codex_queued");
    let status = lab.call(LEAD, &["status", ok["id"].as_str().unwrap()]);
    assert_eq!(status["delivery"]["mode"], "direct");
    assert!(status["read_ms"].is_null());
    let uncertain = proxy(&lab, &exe, "lost", true, None);
    assert_eq!(uncertain["route"], "delivery_unknown");
    let out = lab
        .command(LEAD)
        .env("CODEX_APP_RUNTIME_CLI_PATH", &exe)
        .args(["send", "@worker", "private-body-🌿", "--key", "lost"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let replay: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(replay["id"], uncertain["id"]);
    assert_eq!(replay["duplicate"], true);
    assert!(cues(&lab).is_empty());
    assert!(!hook(&lab, "UserPromptSubmit", "").contains("private-body"));
    let start = json!({"hook_event_name":"UserPromptSubmit","session_id":lab.ids[1],"turn_id":"turn-fixture","cwd":lab.root});
    Lab::decode(lab.pipe(None, &["hook", "codex"], start));
    let prior = lab.call(LEAD, &["send", "@worker", "earlier-message"]);
    assert_eq!(prior["route"], "hook_pending");
    let first = prior["id"].as_str().unwrap();
    let sent = proxy(&lab, &exe, "active", false, Some(first));
    assert_eq!(sent["route"], "codex_steered");
    let sibling = lab.call(LEAD, &["status", first]);
    assert_eq!(sibling["route"], "codex_steered");
    assert_eq!(sibling["delivery"]["batch_size"], 2);
    assert!(!hook(&lab, "PostToolUse", "").contains(first));
}
