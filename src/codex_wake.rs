//! A wake is one native queue submission. A short-lived local server may
//! resume that exact thread and let Codex drain its own queue. It never
//! submits input, starts a turn, interrupts a writer, or changes settings.
use crate::{
    desktop_project,
    identity::{Host, Peer},
    transport,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};
use uuid::Uuid;
use wait_timeout::ChildExt;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Queue {
    Queued {
        native_id: String,
        needs_worker: bool,
    },
    Failed,
    Uncertain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Wake {
    Completed,
    NeedsClient,
    Busy,
    Unavailable,
    Uncertain,
}

const LIMIT: usize = 64 * 1024;
const FRAME: usize = 2 * 1024 * 1024;

fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == id)
}

fn cue(root: &Path, peer: Peer, id: &str) -> Result<String> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil() && valid_id(id),
        "invalid target"
    );
    desktop_project::display(root)?;
    transport::hint(root, peer, &[id.to_owned()])
}

fn command(root: &Path) -> Result<Command> {
    let mut cmd = transport::codex()?;
    transport::isolate_codex(&mut cmd);
    cmd.current_dir(root).env_remove("HIAI_CODEX_WAKE_ID");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}

fn receipt(peer: Peer, stdout: &[u8], stderr: &[u8]) -> Queue {
    let suffix = format!(" for thread {}.", peer.id);
    let id = std::str::from_utf8(stdout)
        .ok()
        .and_then(|s| s.trim().strip_prefix("Queued message "))
        .and_then(|s| s.strip_suffix(&suffix))
        .filter(|id| valid_id(id));
    let Some(native_id) = id else {
        return Queue::Uncertain;
    };
    // Exit 0 means queued, not resumed. Only an explicit no-daemon warning
    // authorizes a worker. Never convert a timeout or another host's refusal
    // into permission to open a second writer.
    let warning = format!(
        "Warning: message was queued, but could not resume thread {}: start a local daemon or specify a server with --remote",
        peer.id
    );
    let needs_worker = String::from_utf8_lossy(stderr)
        .lines()
        .any(|line| line == warning);
    Queue::Queued {
        native_id: native_id.to_owned(),
        needs_worker,
    }
}

fn capture(stream: impl Read + Send + 'static) -> Result<Receiver<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        if stream
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .is_ok()
            && bytes.len() <= LIMIT
        {
            let _ = tx.send(bytes);
        }
    })?;
    Ok(rx)
}

fn queued(child: &mut Child, peer: Peer, end: Instant) -> Result<Queue> {
    let left = || end.saturating_duration_since(Instant::now());
    let out = capture(child.stdout.take().context("no queue stdout")?)?;
    let err = capture(child.stderr.take().context("no queue stderr")?)?;
    ensure!(
        child.wait_timeout(left())?.is_some_and(|s| s.success()),
        "queue result unavailable"
    );
    Ok(receipt(
        peer,
        &out.recv_timeout(left())?,
        &err.recv_timeout(left())?,
    ))
}

pub(crate) fn enqueue(
    root: &Path,
    peer: Peer,
    id: &str,
    timeout: Duration,
    permit: impl FnOnce(&str) -> bool,
) -> Queue {
    let end = Instant::now() + timeout.min(Duration::from_secs(20));
    let spawn = || -> Result<Child> {
        ensure!(!timeout.is_zero(), "no queue budget");
        let message = cue(root, peer, id)?;
        let mut cmd = command(root)?;
        cmd.args([
            "queue",
            "--thread",
            &peer.id.to_string(),
            "--message",
            &message,
            "--resume",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let _admission = crate::team::gate(root, false)?;
        ensure!(
            Instant::now() < end && permit(&message) && Instant::now() < end,
            "queue no longer authorized"
        );
        Ok(cmd.spawn()?)
    };
    let Ok(mut child) = spawn() else {
        return Queue::Failed;
    };
    // Once the executable started, even a non-zero exit may follow a durable
    // queue insertion. The caller must never generate another copy.
    match queued(&mut child, peer, end) {
        Ok(result) => result,
        Err(_) => {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait_timeout(Duration::from_millis(150));
            }
            Queue::Uncertain
        }
    }
}

fn same_root(root: &Path, path: &Value) -> bool {
    path.as_str()
        .is_some_and(|s| desktop_project::matches_root(root, Path::new(s)))
}

fn eligible(root: &Path, tid: &str, details: &Value, index: &Value) -> bool {
    let Some(rows) = index["data"].as_array() else {
        return false;
    };
    if rows.len() != 1 || !index["nextCursor"].is_null() {
        return false;
    }
    let row = &rows[0];
    let common = |t: &Value| {
        t["id"] == tid
            && t["ephemeral"] == false
            && same_root(root, &t["cwd"])
            && t.get("attachedToThreadId") == Some(&Value::Null)
            && t.get("parentThreadId") == Some(&Value::Null)
            && t["status"]["type"] == "notLoaded"
            && t["canAcceptDirectInput"].is_null()
            && t.get("archived").is_none_or(|v| v == false)
            && t["archivedAt"].is_null()
            && t["historyMode"] == "paginated"
            && matches!(t["source"].as_str(), Some("cli" | "vscode"))
            && t["model"].as_str().is_some_and(|s| !s.trim().is_empty())
            && t["modelProvider"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            && t.get("projectId")
                .is_some_and(|p| p.is_null() || p.is_string())
    };
    common(details)
        && common(row)
        && matches!(
            details["threadSource"].as_str(),
            Some("user" | "agent_created_thread" | "hiai.desktop")
        )
        && (row["threadSource"].is_null() || row["threadSource"] == details["threadSource"])
        && ["source", "projectId", "model", "modelProvider"]
            .iter()
            .all(|key| row[*key] == details[*key])
}

fn project_matches(root: &Path, project: &Value, id: &str) -> bool {
    project["id"] == id
        && project["roots"]
            .as_array()
            .is_some_and(|roots| roots.iter().any(|r| same_root(root, &r["path"])))
}

fn queued_client(queue: &Value, native_id: &str, notice: &str) -> Option<String> {
    let rows = queue["data"].as_array()?;
    if rows.len() != 1 || queue.get("nextCursor") != Some(&Value::Null) {
        return None;
    }
    let item = &rows[0];
    if item["id"] != native_id
        || !item["responsesapiClientMetadata"].is_null()
        || !exact_notice(&item["input"], notice)
    {
        return None;
    }
    item["clientUserMessageId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .map(str::to_owned)
}

fn exact_notice(input: &Value, notice: &str) -> bool {
    input == &json!([{"type":"text","text":notice,"text_elements":[]}])
}

struct Server {
    process: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    end: Instant,
    submitted: bool,
    needs_client: bool,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closing our own stdio connection is the normal shutdown path.
        // An admitted queue may be running: never kill a server after resume.
        drop(self.stdin.take());
        if self.submitted {
            let _ = self.process.wait_timeout(Duration::from_secs(4));
        } else if !matches!(
            self.process.wait_timeout(Duration::from_millis(300)),
            Ok(Some(_))
        ) {
            let _ = self.process.kill();
            let _ = self.process.wait_timeout(Duration::from_millis(150));
        }
    }
}

impl Server {
    fn open(root: &Path, native_id: &str, end: Instant) -> Result<Self> {
        let mut cmd = command(root)?;
        ensure!(Instant::now() < end, "no preflight budget");
        let process = cmd
            .args(["app-server", "--stdio"])
            .env("HIAI_CODEX_WAKE_ID", native_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (tx, lines) = mpsc::sync_channel(16);
        let mut app = Self {
            process,
            stdin: None,
            lines,
            end,
            submitted: false,
            needs_client: false,
        };
        app.stdin = app.process.stdin.take();
        let mut reader = BufReader::new(app.process.stdout.take().context("no server stdout")?);
        std::thread::Builder::new().spawn(move || {
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match (&mut reader)
                    .take(FRAME as u64 + 1)
                    .read_until(b'\n', &mut buf)
                {
                    Ok(0) | Err(_) => break,
                    Ok(n) if n > FRAME => {
                        if !buf.ends_with(b"\n") && reader.skip_until(b'\n').is_err() {
                            break;
                        }
                        continue;
                    }
                    Ok(_) => {}
                }
                let Ok(value) = serde_json::from_slice::<Value>(&buf) else {
                    continue;
                };
                // Never retain model deltas, command output, or other chatter.
                if value.get("id").is_none()
                    && !matches!(
                        value["method"].as_str(),
                        Some(
                            "turn/started"
                                | "turn/completed"
                                | "item/started"
                                | "item/completed"
                                | "thread/status/changed"
                                | "thread/closed"
                        )
                    )
                {
                    continue;
                }
                if matches!(
                    value["method"].as_str(),
                    Some("item/started" | "item/completed")
                ) && value["params"]["item"]["type"] != "userMessage"
                {
                    continue;
                }
                if tx.send(value).is_err() {
                    break;
                }
            }
        })?;
        let init = app.call(
            1,
            "initialize",
            json!({
                "clientInfo":{"name":"hiai","title":"HIAI","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true,"requestAttestation":false}
            }),
        )?;
        ensure!(init["userAgent"].is_string(), "invalid initialization");
        app.send(json!({"method":"initialized","params":{}}))?;
        Ok(app)
    }

    fn send(&mut self, v: Value) -> Result<()> {
        let stream = self.stdin.as_mut().context("no server stdin")?;
        serde_json::to_writer(&mut *stream, &v)?;
        stream.write_all(b"\n")?;
        stream.flush()?;
        Ok(())
    }

    fn next(&mut self, running: bool) -> Result<Value> {
        loop {
            let frame = if running {
                self.lines.recv()?
            } else {
                let left = self.end.saturating_duration_since(Instant::now());
                ensure!(!left.is_zero(), "timeout");
                self.lines.recv_timeout(left)?
            };
            if frame.get("method").is_some() && frame.get("id").is_some() {
                // Never grant tool access or impersonate a desktop approver.
                // A request for input or approval can leave mail unread even
                // if Codex subsequently completes the turn normally.
                self.needs_client |= self.submitted;
                self.send(json!({"id":frame["id"],"error":{"code":-32601,
                    "message":"HIAI wake client does not handle server requests"}}))?;
                continue;
            }
            return Ok(frame);
        }
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        ensure!(Instant::now() < self.end, "preflight expired");
        self.send(json!({"id":id,"method":method,"params":params}))?;
        let mut event = self.next(false)?;
        ensure!(
            event["id"] == id && event.get("error").is_none() && event["result"].is_object(),
            "unavailable preflight"
        );
        Ok(event["result"].take())
    }

    fn preflight(
        &mut self,
        root: &Path,
        tid: &str,
        native_id: &str,
        notice: &str,
    ) -> Result<(Value, String)> {
        let info = self.call(
            2,
            "thread/read",
            json!({"threadId":tid,"includeTurns":false}),
        )?;
        let thread = &info["thread"];
        let list = self.call(
            3,
            "thread/list",
            json!({
                "includedThreadIds":[tid],"limit":1,"archived":false,"useStateDbOnly":true,
                "sourceKinds":["cli","vscode"],"modelProviders":[]
            }),
        )?;
        ensure!(eligible(root, tid, thread, &list), "thread not eligible");
        if let Some(id) = thread["projectId"].as_str() {
            ensure!(
                !id.is_empty()
                    && id.len() <= 256
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                "invalid project"
            );
            let result = self.call(4, "project/read", json!({"projectId":id}))?;
            ensure!(
                project_matches(root, &result["project"], id),
                "project mismatch"
            );
        }
        // Check the queue last. Without an atomic conditional-resume API
        // the caller must also serialize wake workers for the same thread.
        let queue = self.call(5, "thread/queue/list", json!({"threadId":tid,"limit":2}))?;
        let client = queued_client(&queue, native_id, notice).context("queue changed")?;
        Ok((thread.clone(), client))
    }

    fn consume(
        &mut self,
        root: &Path,
        thread: &Value,
        client: &str,
        notice: &str,
        admission: std::fs::File,
    ) -> Result<Wake> {
        if Instant::now() >= self.end {
            return Ok(Wake::Unavailable);
        }
        let tid = thread["id"].as_str().context("missing id")?;
        self.submitted = true;
        // No model, permission, workspace, tool or history overrides. Codex
        // owns the writer lock and drains the existing submission itself.
        self.send(json!({"id":6,"method":"thread/resume",
            "params":{"threadId":tid,"excludeTurns":true}}))?;
        // The identity was protected through the final write. A long-running
        // model or an approval request must never hold the roster lock.
        drop(admission);
        let mut accepted = None;
        let mut live = Receipt::default();
        loop {
            // A model or tool may legitimately run much longer than the
            // admission timeout. Do not interrupt a turn already under way.
            let event = self.next(live.running)?;
            if event.get("id").is_some() {
                ensure!(
                    event["id"] == 6 && accepted.is_none(),
                    "unexpected response"
                );
                if event.get("error").is_some() {
                    if live.turn.is_none()
                        && event.get("result").is_none()
                        && event["error"]["code"] == -32600
                        && event["error"]["message"]
                            == format!("thread {tid} already has an active writer")
                    {
                        return Ok(Wake::Busy);
                    }
                    return Ok(Wake::Uncertain);
                }
                let r = &event["result"];
                accepted = Some(
                    r["thread"]["id"] == tid
                        && same_root(root, &r["thread"]["cwd"])
                        && same_root(root, &r["cwd"])
                        && r["thread"]["projectId"] == thread["projectId"]
                        && r["model"] == thread["model"]
                        && r["modelProvider"] == thread["modelProvider"],
                );
            } else {
                let was_running = live.running;
                live.observe(&event, tid, client, notice)?;
                // Codex normally announces idle just before turn/completed.
                // Allow that final receipt to arrive, but do not wait forever
                // if a corrupt or oversized terminal frame was discarded.
                if was_running && !live.running {
                    self.end = Instant::now() + Duration::from_secs(3);
                }
            }
            if let (Some(verified), Some(done)) = (accepted, live.done) {
                return Ok(if verified && live.matched && !live.conflict {
                    if self.needs_client {
                        Wake::NeedsClient
                    } else if done {
                        Wake::Completed
                    } else {
                        Wake::Uncertain
                    }
                } else {
                    Wake::Uncertain
                });
            }
        }
    }
}

#[derive(Default)]
struct Receipt {
    turn: Option<String>,
    running: bool,
    matched: bool,
    conflict: bool,
    done: Option<bool>,
}

impl Receipt {
    fn observe(&mut self, event: &Value, tid: &str, client: &str, notice: &str) -> Result<()> {
        let p = &event["params"];
        if p["threadId"] != tid {
            return Ok(());
        }
        match event["method"].as_str() {
            Some("thread/status/changed") => match p["status"]["type"].as_str() {
                Some("active") => self.running = true,
                Some("idle" | "notLoaded" | "systemError") => self.running = false,
                _ => {}
            },
            Some("turn/started") => {
                let id = p["turn"]["id"]
                    .as_str()
                    .filter(|s| valid_id(s))
                    .context("invalid turn")?;
                self.conflict |= self.turn.is_some() || p["turn"]["status"] != "inProgress";
                self.turn = Some(id.to_owned());
                self.running = true;
            }
            Some("item/started" | "item/completed") if p["item"]["type"] == "userMessage" => {
                let item = &p["item"];
                if self.turn.is_some()
                    && p["turnId"].as_str() == self.turn.as_deref()
                    && item["clientId"] == client
                    && exact_notice(&item["content"], notice)
                {
                    self.matched = true;
                } else {
                    self.conflict = true;
                }
            }
            Some("turn/completed")
                if self.turn.is_some() && p["turn"]["id"].as_str() == self.turn.as_deref() =>
            {
                self.running = false;
                self.done =
                    Some(p["turn"]["status"] == "completed" && p["turn"]["error"].is_null());
            }
            Some("thread/closed") => anyhow::bail!("closed"),
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn consume(
    root: &Path,
    peer: Peer,
    id: &str,
    native_id: &str,
    timeout: Duration,
    permit: impl FnOnce() -> bool,
) -> Wake {
    if timeout.is_zero() || !valid_id(native_id) {
        return Wake::Unavailable;
    }
    let end = Instant::now() + timeout.min(Duration::from_secs(30));
    let Ok(notice) = cue(root, peer, id) else {
        return Wake::Unavailable;
    };
    let Ok(mut app) = Server::open(root, native_id, end) else {
        return Wake::Unavailable;
    };
    let Ok((thread, client)) = app.preflight(root, &peer.id.to_string(), native_id, &notice) else {
        return Wake::Unavailable;
    };
    let Ok(admission) = crate::team::gate(root, false) else {
        return Wake::Unavailable;
    };
    if Instant::now() >= end || !permit() {
        return Wake::Unavailable;
    }
    app.consume(root, &thread, &client, &notice, admission)
        .unwrap_or(Wake::Uncertain)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"C:\fixture\project";
    const THREAD: &str = "018c49d4-cf56-7340-b9d5-fa93badc0569";
    const NATIVE: &str = "018c49d4-d69c-7843-a5e5-dc839089fadc";
    const TURN: &str = "018c49d4-1a23-7664-b089-658ea2290964";

    #[test]
    fn native_receipt_binds_thread_and_only_confirms_enqueue() {
        let peer = Peer::new(Host::Codex, THREAD).unwrap();
        let output = format!("Queued message {NATIVE} for thread {THREAD}.\r\n");
        let warning = format!(
            "Warning: message was queued, but could not resume thread {THREAD}: start a local daemon or specify a server with --remote\r\n"
        );
        let expected = |needs_worker| Queue::Queued {
            native_id: NATIVE.into(),
            needs_worker,
        };
        assert_eq!(receipt(peer, output.as_bytes(), b""), expected(false));
        assert_eq!(
            receipt(peer, output.as_bytes(), warning.as_bytes()),
            expected(true)
        );
        assert_eq!(
            receipt(
                peer,
                output.as_bytes(),
                warning.replace(THREAD, TURN).as_bytes()
            ),
            expected(false)
        );
        for malformed in [
            String::new(),
            output.replace(THREAD, TURN),
            output.replace(NATIVE, "unknown"),
            format!("{output}{output}"),
        ] {
            assert_eq!(
                receipt(peer, malformed.as_bytes(), warning.as_bytes()),
                Queue::Uncertain
            );
        }
        assert_eq!(
            enqueue(Path::new(ROOT), peer, NATIVE, Duration::ZERO, |_| panic!(
                "no budget"
            )),
            Queue::Failed
        );
        assert_eq!(
            consume(
                Path::new(ROOT),
                peer,
                TURN,
                NATIVE,
                Duration::ZERO,
                || panic!("no budget")
            ),
            Wake::Unavailable
        );
    }

    #[test]
    fn target_requires_a_single_unarchived_local_non_attached_thread() {
        let root = Path::new(ROOT);
        let detail = json!({"id":THREAD,"cwd":ROOT,"projectId":"p","source":"vscode","threadSource":"user",
            "model":"fixture","modelProvider":"test","status":{"type":"notLoaded"},
            "historyMode":"paginated","parentThreadId":null,"attachedToThreadId":null,"ephemeral":false});
        let mut row = detail.clone();
        row["threadSource"] = Value::Null;
        let index = json!({"data":[row],"nextCursor":null});
        assert!(eligible(root, THREAD, &detail, &index));
        for (field, bad) in [
            ("id", json!(TURN)),
            ("cwd", json!(r"C:\another")),
            ("source", json!("exec")),
            ("threadSource", json!("hiai.team")),
            ("parentThreadId", json!(TURN)),
            ("attachedToThreadId", json!(TURN)),
            ("projectId", json!("other")),
            ("model", json!("other")),
            ("status", json!({"type":"active"})),
            ("canAcceptDirectInput", json!(true)),
            ("archived", json!(true)),
            ("archivedAt", json!(1)),
            ("ephemeral", json!(true)),
        ] {
            let mut d = detail.clone();
            d[field] = bad;
            assert!(!eligible(root, THREAD, &d, &index), "{field}");
        }
        assert!(!eligible(
            root,
            THREAD,
            &detail,
            &json!({"data":[],"nextCursor":null})
        ));
        let project =
            json!({"id":"p","name":"custom label","roots":[{"path":r"C:\another"},{"path":ROOT}]});
        assert!(project_matches(root, &project, "p"));
        assert!(!project_matches(root, &project, "q"));
        assert!(!project_matches(Path::new(r"C:\different"), &project, "p"));
    }

    #[test]
    fn terminal_status_limits_wait_without_faking_a_completion() -> Result<()> {
        let mut r = Receipt::default();
        let state = |tid: &str, status: &str| {
            json!({"method":"thread/status/changed",
            "params":{"threadId":tid,"status":{"type":status}}})
        };
        r.observe(&state(THREAD, "idle"), THREAD, "client", "notice")?;
        assert!(!r.running);
        r.observe(&state(THREAD, "active"), THREAD, "client", "notice")?;
        assert!(r.running);
        r.observe(&state(NATIVE, "idle"), THREAD, "client", "notice")?;
        assert!(r.running);
        r.observe(&state(THREAD, "idle"), THREAD, "client", "notice")?;
        assert!(!r.running && r.done.is_none());
        Ok(())
    }

    #[test]
    fn a_different_or_additional_submission_must_not_be_resumed() {
        let item = json!({"id":NATIVE,"clientUserMessageId":"client",
            "input":[{"type":"text","text":"fixture","text_elements":[]}],
            "responsesapiClientMetadata":null});
        let queue = json!({"data":[item],"nextCursor":null});
        assert_eq!(
            queued_client(&queue, NATIVE, "fixture").as_deref(),
            Some("client")
        );
        assert!(queued_client(&queue, TURN, "fixture").is_none());
        assert!(queued_client(&queue, NATIVE, "other").is_none());
        for other in [
            json!({"data":[],"nextCursor":null}),
            json!({"data":[item,item],"nextCursor":null}),
            json!({"data":[item],"nextCursor":"more"}),
        ] {
            assert!(queued_client(&other, NATIVE, "fixture").is_none());
        }
        let mut mixed = queue.clone();
        mixed["data"][0]["input"][0]["text_elements"] = json!([{"x":1}]);
        assert!(queued_client(&mixed, NATIVE, "fixture").is_none());
    }

    #[test]
    fn completion_requires_exact_client_id_content_and_turn() -> Result<()> {
        for (client, text, valid) in [
            ("client", "notice", true),
            ("other", "notice", false),
            ("client", "other", false),
        ] {
            let mut r = Receipt::default();
            let mut check = |method: &str, params: Value| {
                r.observe(
                    &json!({"method":method,"params":params}),
                    THREAD,
                    "client",
                    "notice",
                )
            };
            check(
                "turn/started",
                json!({"threadId":THREAD,"turn":{"id":TURN,"status":"inProgress"}}),
            )?;
            check(
                "item/started",
                json!({"threadId":THREAD,"turnId":TURN,"item":{"type":"userMessage","clientId":client,
                "content":[{"type":"text","text":text,"text_elements":[]}]}}),
            )?;
            check(
                "turn/completed",
                json!({"threadId":THREAD,"turn":{"id":NATIVE,"status":"completed"}}),
            )?;
            assert!(r.done.is_none());
            r.observe(
                &json!({"method":"turn/completed","params":{"threadId":THREAD,
                "turn":{"id":TURN,"status":"completed"}}}),
                THREAD,
                "client",
                "notice",
            )?;
            assert_eq!(r.done, Some(true));
            assert_eq!(r.matched && !r.conflict, valid);
        }
        Ok(())
    }
}
