//! Offer input only to the exact resident thread on the connected local
//! Codex server. Use turn/steer for a verified live turn, thread/queue/add
//! for an idle desktop. Never start, interrupt, resume, or list other work.
//! The official proxy is a WebSocket byte tunnel, not an app-server --stdio
//! instance. It cannot launch a daemon, load a thread or start a turn here.
use crate::{
    desktop_project,
    identity::{Host, Peer},
    transport,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Child, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use wait_timeout::ChildExt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Accepted,
    /// No steer was written, or the server explicitly refused it.
    Unavailable,
    /// The request might already have been delivered. Never queue it again.
    Uncertain,
}

const READING: u8 = 0;
const SENDING: u8 = 1;
const CANCELLED: u8 = 2;
const FRAME: usize = 512 * 1024;

// Explicit per-command opt-in. Never serialize a host response, error,
// path, address, request parameter or any user-controlled string.
pub(crate) fn trace(stage: &'static str) {
    if std::env::var_os("HIAI_DELIVERY_DIAGNOSTICS").is_some_and(|s| s == "1") {
        let _ = writeln!(io::stderr().lock(), "HIAI_DIRECT {stage}");
    }
}

/// Cancellation and the first steer write compete on the same gate. A late
/// worker cannot send after its caller has decided to use another route.
struct Gate {
    deadline: Instant,
    state: AtomicU8,
}

impl Gate {
    fn check(&self) -> io::Result<()> {
        if self.state.load(SeqCst) == CANCELLED || Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    fn cancel(&self) -> Outcome {
        match self.state.swap(CANCELLED, SeqCst) {
            READING => Outcome::Unavailable,
            _ => Outcome::Uncertain,
        }
    }
}

struct Pipe<R, W> {
    input: R,
    output: W,
    gate: Arc<Gate>,
    steering: bool,
    remaining: usize,
}

impl<R: Read, W> Read for Pipe<R, W> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.gate.check()?;
        let max = self.remaining.min(buf.len());
        let size = self.input.read(&mut buf[..max])?;
        self.remaining -= size;
        Ok(size)
    }
}

impl<R, W: Write> Write for Pipe<R, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.gate.check()?;
        let first = self.steering && self.gate.state.load(SeqCst) != SENDING;
        if first {
            self.gate
                .state
                .compare_exchange(READING, SENDING, SeqCst, SeqCst)
                .map_err(|_| io::ErrorKind::TimedOut)?;
        }
        let written = self.output.write(buf);
        if first && !matches!(written, Ok(n) if n > 0) {
            // A failed first write committed zero bytes. Never undo a timeout.
            let _ = self
                .gate
                .state
                .compare_exchange(SENDING, READING, SeqCst, SeqCst);
        }
        written
    }

    fn flush(&mut self) -> io::Result<()> {
        self.gate.check()?;
        self.output.flush()
    }
}

type Client<R, W> = WebSocket<Pipe<R, W>>;

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_write_buffer_size(FRAME)
        .max_message_size(Some(FRAME))
        .max_frame_size(Some(FRAME))
}

#[derive(Deserialize)]
struct Reply {
    id: Option<u64>,
    method: Option<String>,
    result: Option<Value>,
    error: Option<Value>,
}

fn request<R: Read, W: Write>(
    ws: &mut Client<R, W>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Reply> {
    let body = json!({"id":id,"method":method,"params":params}).to_string();
    ws.send(Message::text(body))?;
    // A streaming turn can interleave many small deltas with the reply.
    // The shared time and byte budgets still cover the entire exchange.
    for _ in 0..512 {
        match ws.read()? {
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(text) => {
                // Notification params are ignored by serde. Never approve
                // server requests, and never answer for a different client.
                let response: Reply = serde_json::from_str(text.as_str())?;
                if response.method.is_some() {
                    ensure!(response.id.is_none(), "unexpected server request");
                    continue;
                }
                ensure!(
                    response.id == Some(id)
                        && response.result.is_some() != response.error.is_some(),
                    "ambiguous RPC response"
                );
                return Ok(response);
            }
            _ => bail!("unexpected proxy frame"),
        }
    }
    bail!("too many notifications")
}

fn initialize<R: Read, W: Write>(ws: &mut Client<R, W>) -> Result<()> {
    let init = request(
        ws,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"hiai","title":"HIAI","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"requestAttestation":false}
        }),
    )?;
    ensure!(
        init.result.is_some_and(|v| v["userAgent"].is_string()),
        "invalid initialization"
    );
    ws.send(Message::text(
        json!({"method":"initialized","params":{}}).to_string(),
    ))?;
    Ok(())
}

fn exchange<R: Read, W: Write>(
    ws: &mut Client<R, W>,
    root: &Path,
    peer: Peer,
    turn: Option<&str>,
    reserve: impl FnOnce() -> Option<String>,
) -> Result<Outcome> {
    trace("initialize");
    initialize(ws)?;
    let thread_id = peer.id.to_string();
    // Check the target before requesting the protected content.
    // Never enumerate loaded threads or hydrate a conversation's history.
    trace("thread_read");
    let meta = request(
        ws,
        2,
        "thread/read",
        json!({"threadId":thread_id,"includeTurns":false}),
    )?
    .result
    .context("thread unavailable")?;
    let thread = &meta["thread"];
    trace(match thread["status"]["type"].as_str() {
        Some("idle") => "thread_idle",
        Some("notLoaded") => "thread_unloaded",
        Some("active") => "thread_active",
        _ => "thread_state_unsupported",
    });
    trace("thread_identity");
    ensure!(
        thread["id"] == thread_id
            && thread["ephemeral"] == false
            && thread["threadSource"] != "hiai.team"
            && thread["parentThreadId"].is_null()
            && thread["attachedToThreadId"].is_null()
            && thread["archivedAt"].is_null()
            && thread.get("archived").is_none_or(|v| v == false),
        "thread is not an eligible live target"
    );
    trace("thread_project");
    ensure!(
        thread["cwd"]
            .as_str()
            .is_some_and(|dir| desktop_project::matches_root(root, Path::new(dir))),
        "thread is not an eligible live target"
    );
    trace("project_exact");
    let Some(turn) = turn else {
        trace("queue_idle_check");
        ensure!(thread["status"]["type"] == "idle", "thread is not idle");
        trace("queue_source_check");
        ensure!(
            matches!(thread["source"].as_str(), Some("vscode" | "cli")),
            "unsupported desktop source"
        );
        trace("queue_origin_check");
        ensure!(
            matches!(
                thread["threadSource"].as_str(),
                Some("user" | "agent_created_thread" | "hiai.desktop")
            ),
            "not an idle desktop target"
        );
        ws.flush()?;
        ws.get_ref().gate.check()?;
        trace("queue_authorize");
        let cue = reserve().context("queue no longer authorized")?;
        let client = uuid::Uuid::new_v4().to_string();
        let input = json!([{"type":"text","text":cue,"text_elements":[]}]);
        ws.get_mut().steering = true;
        trace("queue_add");
        let reply = request(
            ws,
            3,
            "thread/queue/add",
            json!({
                "threadId":thread_id,"clientUserMessageId":client,"input":input
            }),
        )?;
        if let Some(result) = reply.result {
            let outcome = queue_receipt(&result, &thread_id, &client, &input);
            trace(if outcome == Outcome::Accepted {
                "queue_confirmed"
            } else {
                "queue_ambiguous"
            });
            return Ok(outcome);
        }
        // Method-not-found on an older proxy proves this method was never
        // executed. Any other error after a write is deliberately final.
        trace("queue_rpc_rejected");
        return Ok(
            if reply
                .error
                .is_some_and(|v| v["code"] == -32601 && v["message"].is_string())
            {
                Outcome::Unavailable
            } else {
                Outcome::Uncertain
            },
        );
    };
    ensure!(
        thread["status"]["type"] == "active"
            && thread["status"]["activeFlags"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && thread["canAcceptDirectInput"] == true,
        "not a steerable turn"
    );
    trace("turn_read");
    let page = request(
        ws,
        3,
        "thread/turns/list",
        json!({
            "threadId":thread_id,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"
        }),
    )?
    .result
    .context("turn unavailable")?;
    let turns = page["data"].as_array().context("missing turns")?;
    ensure!(
        page.get("threadId").is_none_or(|id| id == &thread_id)
            && turns.len() == 1
            && turns[0]["id"] == turn
            && turns[0].get("threadId").is_none_or(|id| id == &thread_id)
            && turns[0]["status"] == "inProgress"
            && turns[0]["itemsView"] == "notLoaded"
            && turns[0]["error"].is_null()
            && turns[0]["completedAt"].is_null(),
        "turn is no longer active"
    );

    // Flush any automatic pong before reserving the mailbox notification.
    // A synchronous hook may have delivered it during the handshake.
    ws.flush()?;
    ws.get_ref().gate.check()?;
    trace("turn_authorize");
    let cue = reserve().context("notice no longer available")?;
    ws.get_mut().steering = true;
    // The server checks this same turn precondition atomically at delivery.
    trace("turn_steer");
    let reply = request(
        ws,
        4,
        "turn/steer",
        json!({
            "threadId":thread_id,"expectedTurnId":turn,
            "input":[{"type":"text","text":cue,"text_elements":[]}]
        }),
    )?;
    if let Some(result) = reply.result {
        return Ok(
            if result["turnId"] == turn
                && result.get("threadId").is_none_or(|id| id == &thread_id)
                && result["error"].is_null()
            {
                Outcome::Accepted
            } else {
                Outcome::Uncertain
            },
        );
    }
    let error = reply.error.context("ambiguous steer")?;
    // Only failures known to precede delivery permit fallback. In particular
    // an internal error or a disconnected response is not proof of rejection.
    Ok(
        if error["message"].is_string()
            && (matches!(
                error["code"].as_i64(),
                Some(-32600 | -32601 | -32602 | -32001)
            ) || matches!(
                error["data"]["activeTurnNotSteerable"]["turnKind"].as_str(),
                Some("review" | "compact")
            ))
        {
            Outcome::Unavailable
        } else {
            Outcome::Uncertain
        },
    )
}

struct Proxy(Child);

impl Drop for Proxy {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait_timeout(Duration::from_millis(150));
        }
    }
}

fn queue_receipt(result: &Value, thread: &str, client: &str, input: &Value) -> Outcome {
    let item = &result["queuedSubmission"];
    if result.get("threadId").is_none_or(|t| t == thread)
        && item.get("threadId").is_none_or(|t| t == thread)
        && result["error"].is_null()
        && item["error"].is_null()
        && item["id"].as_str().is_some_and(|id| {
            uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == id)
        })
        && item["clientUserMessageId"] == client
        && &item["input"] == input
    {
        Outcome::Accepted
    } else {
        Outcome::Uncertain
    }
}

enum Event {
    Spawned(Proxy),
    Reserve(mpsc::Sender<String>),
    Done(Outcome),
}

fn connect(
    gate: Arc<Gate>,
    tx: &mpsc::Sender<Event>,
) -> Result<Client<std::process::ChildStdout, std::process::ChildStdin>> {
    gate.check()?;
    trace("proxy_lookup");
    let mut cmd = transport::codex()?;
    transport::isolate_codex(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    gate.check()?;
    trace("proxy_spawn");
    let mut proxy = Proxy(
        cmd.args(["app-server", "proxy"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let pipe = Pipe {
        input: proxy.0.stdout.take().context("proxy output")?,
        output: proxy.0.stdin.take().context("proxy input")?,
        gate,
        steering: false,
        remaining: 4 * FRAME,
    };
    tx.send(Event::Spawned(proxy))
        .map_err(|_| anyhow::anyhow!("cancelled"))?;
    // This URI only builds the Upgrade request. The transport is the official
    // local proxy's pipes; no TCP connection or externally supplied IPC path.
    trace("proxy_upgrade");
    let (ws, _) = client_with_config("ws://localhost/rpc", pipe, Some(config()))
        .map_err(|_| anyhow::anyhow!("proxy upgrade failed"))?;
    Ok(ws)
}

fn reserve_on_caller(tx: &mpsc::Sender<Event>, deadline: Instant) -> Option<String> {
    let (confirm, response) = mpsc::channel();
    tx.send(Event::Reserve(confirm)).ok()?;
    response
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

/// Render only after checking the desktop metadata, on the caller's DB
/// thread. The proxy receives no body in its argv or environment.
pub(crate) fn deliver(
    root: &Path,
    peer: Peer,
    expected_turn: Option<&str>,
    timeout: Duration,
    reserve: impl FnOnce() -> Option<String>,
) -> Outcome {
    trace(if expected_turn.is_some() {
        "turn_probe"
    } else {
        "queue_probe"
    });
    if peer.host != Host::Codex
        || peer.id.is_nil()
        || timeout.is_zero()
        || expected_turn.is_some_and(|turn| {
            turn.is_empty()
                || turn.len() > 128
                || !turn
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        || !desktop_project::matches_root(root, root)
    {
        return Outcome::Unavailable;
    }
    let gate = Arc::new(Gate {
        deadline: Instant::now() + timeout.min(Duration::from_secs(20)),
        state: AtomicU8::new(READING),
    });
    let root = root.to_path_buf();
    let turn = expected_turn.map(str::to_owned);
    let (tx, rx) = mpsc::channel();
    let worker = gate.clone();
    if std::thread::Builder::new()
        .spawn(move || {
            let deadline = worker.deadline;
            if let Ok(mut ws) = connect(worker, &tx)
                && let Ok(outcome) = exchange(&mut ws, &root, peer, turn.as_deref(), || {
                    reserve_on_caller(&tx, deadline)
                })
            {
                let _ = tx.send(Event::Done(outcome));
            }
        })
        .is_err()
    {
        return Outcome::Unavailable;
    }
    let result = supervise(&gate, rx, reserve);
    if Instant::now() >= gate.deadline {
        trace("deadline")
    }
    trace(match result {
        Outcome::Accepted => "accepted",
        Outcome::Unavailable => "unavailable",
        Outcome::Uncertain => "uncertain",
    });
    result
}

fn supervise(
    gate: &Gate,
    rx: mpsc::Receiver<Event>,
    reserve: impl FnOnce() -> Option<String>,
) -> Outcome {
    // The supervising thread owns the proxy while the worker blocks on I/O.
    // Dropping it closes the pipe on timeout; the gate prevents late writes.
    let mut _proxy = None;
    let mut authorize = Some(reserve);
    loop {
        match rx.recv_timeout(gate.deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Spawned(child)) => _proxy = Some(child),
            Ok(Event::Reserve(confirm)) => {
                let cue = gate
                    .check()
                    .ok()
                    .and_then(|_| authorize.take())
                    .and_then(|f| f())
                    .filter(|s| !s.is_empty() && s.len() <= 16384);
                if gate.check().is_err() || !cue.is_some_and(|c| confirm.send(c).is_ok()) {
                    return gate.cancel();
                }
            }
            Ok(Event::Done(outcome)) => return outcome,
            Err(_) => return gate.cancel(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, io::Cursor};
    use tungstenite::protocol::Role;

    const THREAD: &str = "018c49d4-cf56-7340-b9d5-fa93badc0569";
    const TURN: &str = "018c49d4-d69c-7843-a5e5-dc839089fadc";
    const ROOT: &str = r"C:\work\test";

    fn gate() -> Arc<Gate> {
        Arc::new(Gate {
            deadline: Instant::now() + Duration::from_secs(5),
            state: AtomicU8::new(READING),
        })
    }

    fn good() -> Vec<Value> {
        vec![
            json!({"id":1,"result":{"userAgent":"test"}}),
            json!({"id":2,"result":{"thread":{"id":THREAD,"cwd":ROOT,"ephemeral":false,
                "canAcceptDirectInput":true,"status":{"type":"active","activeFlags":[]}}}}),
            json!({"id":3,"result":{"data":[{"id":TURN,"status":"inProgress","itemsView":"notLoaded","items":[]}]}}),
            json!({"id":4,"result":{"turnId":TURN}}),
        ]
    }

    // Exercise actual WebSocket framing (including masks) in memory, with
    // no child process, network, daemon, user data or model invocation.
    fn simulate(replies: Vec<Value>, reserve: impl FnOnce() -> bool) -> (Outcome, Vec<Value>) {
        simulate_channel(replies, Some(TURN), reserve)
    }

    fn simulate_channel(
        replies: Vec<Value>,
        turn: Option<&str>,
        reserve: impl FnOnce() -> bool,
    ) -> (Outcome, Vec<Value>) {
        let mut server = WebSocket::from_raw_socket(Cursor::new(vec![]), Role::Server, None);
        for reply in replies {
            server.send(Message::text(reply.to_string())).unwrap();
        }
        let gate = gate();
        let pipe = Pipe {
            input: Cursor::new(server.get_ref().get_ref().clone()),
            output: vec![],
            gate: gate.clone(),
            steering: false,
            remaining: 4 * FRAME,
        };
        let mut client = WebSocket::from_raw_socket(pipe, Role::Client, Some(config()));
        let peer = Peer::new(Host::Codex, THREAD).unwrap();
        let outcome = exchange(&mut client, Path::new(ROOT), peer, turn, || {
            reserve().then(|| "mailbox notice".to_owned())
        })
        .unwrap_or_else(|_| gate.cancel());
        let mut decoder = WebSocket::from_raw_socket(
            Cursor::new(client.get_ref().output.clone()),
            Role::Server,
            None,
        );
        let mut sent = vec![];
        while let Ok(Message::Text(text)) = decoder.read() {
            sent.push(serde_json::from_str(text.as_str()).unwrap());
        }
        (outcome, sent)
    }

    #[test]
    fn queue_only_after_verified_idle_target_and_never_replay_after_a_lost_receipt() {
        let mut replies = good();
        replies.truncate(2);
        let t = &mut replies[1]["result"]["thread"];
        t["status"] = json!({"type":"idle"});
        t["threadSource"] = json!("user");
        t["source"] = json!("vscode");
        let (outcome, sent) = simulate_channel(replies.clone(), None, || true);
        assert_eq!(outcome, Outcome::Uncertain);
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[3]["method"], "thread/queue/add");
        let p = &sent[3]["params"];
        assert_eq!(p["threadId"], THREAD);
        let client = p["clientUserMessageId"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(client).is_ok());
        assert_eq!(p["input"][0]["text"], "mailbox notice");
        let mut receipt =
            json!({"queuedSubmission":{"id":TURN,"clientUserMessageId":client,"input":p["input"]}});
        assert_eq!(
            queue_receipt(&receipt, THREAD, client, &p["input"]),
            Outcome::Accepted
        );
        assert_eq!(
            queue_receipt(&receipt, THREAD, TURN, &p["input"]),
            Outcome::Uncertain
        );
        assert_eq!(
            queue_receipt(&receipt, THREAD, client, &json!([])),
            Outcome::Uncertain
        );
        receipt["queuedSubmission"]["threadId"] = json!(TURN);
        assert_eq!(
            queue_receipt(&receipt, THREAD, client, &p["input"]),
            Outcome::Uncertain
        );
        let (outcome, sent) = simulate_channel(replies.clone(), None, || false);
        assert_eq!(outcome, Outcome::Unavailable);
        assert_eq!(sent.len(), 3);
        for (key, v) in [
            ("archived", json!(true)),
            ("parentThreadId", json!(TURN)),
            ("id", json!(TURN)),
            ("threadSource", json!("hiai.team")),
            ("status", json!({"type":"active"})),
        ] {
            let mut bad = replies.clone();
            bad[1]["result"]["thread"][key] = v;
            let (outcome, sent) = simulate_channel(bad, None, || panic!("not eligible"));
            assert_eq!(outcome, Outcome::Unavailable);
            assert_eq!(sent.len(), 3);
        }
    }

    #[test]
    fn one_exact_steer_after_metadata_only_preflight() {
        let mut replies = good();
        replies.insert(
            2,
            json!({"method":"thread/status/changed","params":{"ignored":true}}),
        );
        let (outcome, sent) = simulate(replies, || true);
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(
            sent.iter()
                .map(|m| m["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "initialized",
                "thread/read",
                "thread/turns/list",
                "turn/steer"
            ]
        );
        assert_eq!(
            sent[2]["params"],
            json!({"threadId":THREAD,"includeTurns":false})
        );
        assert_eq!(
            sent[3]["params"],
            json!({"threadId":THREAD,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"})
        );
        assert_eq!(
            sent[4]["params"],
            json!({"threadId":THREAD,"expectedTurnId":TURN,
            "input":[{"type":"text","text":"mailbox notice","text_elements":[]}]})
        );
    }

    #[test]
    fn streaming_deltas_do_not_displace_the_steer_ack() {
        let mut replies = good();
        let ack = replies.pop().unwrap();
        replies.extend((0..120).map(|_| {
            json!({
                "method":"item/agentMessage/delta", "params":{"delta":"ignored"}
            })
        }));
        replies.push(ack);
        let (outcome, sent) = simulate(replies, || true);
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(
            sent.iter()
                .filter(|item| item["method"] == "turn/steer")
                .count(),
            1
        );
    }

    #[test]
    fn invalid_targets_never_reserve_or_steer() {
        for (pointer, bad) in [
            ("/1/result/thread/id", json!(TURN)),
            ("/1/result/thread/cwd", json!(r"C:\another")),
            ("/1/result/thread/canAcceptDirectInput", json!(false)),
            ("/1/result/thread/canAcceptDirectInput", Value::Null),
            ("/1/result/thread/ephemeral", json!(true)),
            ("/1/result/thread/status/type", json!("notLoaded")),
            ("/1/result/thread/status/type", json!("idle")),
            (
                "/1/result/thread/status/activeFlags",
                json!(["waitingOnApproval"]),
            ),
            ("/2/result/data/0/status", json!("completed")),
            ("/2/result/data/0/id", json!(THREAD)),
            ("/2/result/data/0/itemsView", json!("full")),
            ("/2/result/data", json!([])),
            (
                "/2",
                json!({"id":3,"method":"item/commandExecution/requestApproval"}),
            ),
        ] {
            let mut replies = Value::Array(good());
            *replies.pointer_mut(pointer).unwrap() = bad;
            let (outcome, sent) = simulate(replies.as_array().unwrap().clone(), || {
                panic!("premature reservation")
            });
            assert_eq!(outcome, Outcome::Unavailable, "{pointer}");
            assert!(sent.iter().all(|m| m["method"] != "turn/steer"));
        }
    }

    #[test]
    fn lost_ack_or_ambiguous_result_cannot_fall_through_to_queue() {
        for reply in [
            None,
            Some(json!({"id":4,"result":{"turnId":THREAD}})),
            Some(json!({"id":7,"result":{"turnId":TURN}})),
            Some(json!({"id":4,"result":{"turnId":TURN},"error":{"code":-32600,"message":"bad"}})),
            Some(json!({"id":4,"error":{"code":-32603,"message":"internal error"}})),
        ] {
            let mut replies = good();
            replies.pop();
            replies.extend(reply);
            let (outcome, sent) = simulate(replies, || true);
            assert_eq!(outcome, Outcome::Uncertain);
            assert_eq!(sent.len(), 5);
        }
        let mut rejected = good();
        rejected[3] = json!({"id":4,"error":{"code":-32602,"message":"turn mismatch"}});
        assert_eq!(simulate(rejected, || true).0, Outcome::Unavailable);
    }

    #[test]
    fn final_reservation_runs_once_on_calling_thread_and_can_veto() {
        let (outcome, sent) = simulate(good(), || false);
        assert_eq!(outcome, Outcome::Unavailable);
        assert_eq!(sent.len(), 4);
        for granted in [false, true] {
            let gate = gate();
            let deadline = gate.deadline;
            let (tx, rx) = mpsc::channel();
            let join = std::thread::spawn(move || {
                let allowed = reserve_on_caller(&tx, deadline).is_some();
                if allowed {
                    tx.send(Event::Done(Outcome::Accepted)).unwrap();
                }
                allowed
            });
            let caller = std::thread::current().id();
            let calls = Cell::new(0);
            let outcome = supervise(&gate, rx, || {
                assert_eq!(std::thread::current().id(), caller);
                calls.set(calls.get() + 1);
                granted.then(|| "mailbox notice".to_owned())
            });
            assert_eq!(join.join().unwrap(), granted);
            assert_eq!(calls.get(), 1);
            assert_eq!(
                outcome,
                if granted {
                    Outcome::Accepted
                } else {
                    Outcome::Unavailable
                }
            );
        }
    }

    #[test]
    fn cancellation_and_partial_writes_cannot_race_fallback() {
        for (capacity, expected) in [(0, Outcome::Unavailable), (1, Outcome::Uncertain)] {
            let gate = gate();
            let mut sink = [0; 2];
            let mut pipe = Pipe {
                input: io::empty(),
                output: &mut sink[..capacity],
                gate: gate.clone(),
                steering: true,
                remaining: FRAME,
            };
            assert!(pipe.write_all(b"ab").is_err());
            assert_eq!(gate.cancel(), expected);
            assert!(pipe.write(b"x").is_err());
        }
        let gate = gate();
        let mut pipe = Pipe {
            input: io::empty(),
            output: vec![],
            gate: gate.clone(),
            steering: true,
            remaining: FRAME,
        };
        assert_eq!(gate.cancel(), Outcome::Unavailable);
        assert!(pipe.write(b"late").is_err());
        assert!(pipe.output.is_empty());
    }
}
