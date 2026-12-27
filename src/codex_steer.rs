//! Steer only a running turn on the already connected local Codex server.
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
    turn: &str,
    cue: &str,
    reserve: impl FnOnce() -> bool,
) -> Result<Outcome> {
    initialize(ws)?;
    let thread_id = peer.id.to_string();
    // An exact active read with direct input capability proves residency.
    // Never enumerate loaded threads or hydrate a conversation's history.
    let meta = request(
        ws,
        2,
        "thread/read",
        json!({"threadId":thread_id,"includeTurns":false}),
    )?
    .result
    .context("thread unavailable")?;
    let thread = &meta["thread"];
    ensure!(
        thread["id"] == thread_id
            && thread["status"]["type"] == "active"
            && thread["status"]["activeFlags"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && thread["canAcceptDirectInput"] == true
            && thread["ephemeral"] == false
            && thread["threadSource"] != "hiai.team"
            && thread["cwd"]
                .as_str()
                .is_some_and(|dir| desktop_project::matches_root(root, Path::new(dir))),
        "thread is not an eligible live target"
    );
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
    ensure!(reserve(), "notice no longer available");
    ws.get_mut().steering = true;
    // The server checks this same turn precondition atomically at delivery.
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

enum Event {
    Spawned(Proxy),
    Reserve(mpsc::Sender<bool>),
    Done(Outcome),
}

fn connect(
    gate: Arc<Gate>,
    tx: &mpsc::Sender<Event>,
) -> Result<Client<std::process::ChildStdout, std::process::ChildStdin>> {
    gate.check()?;
    let mut cmd = transport::codex()?;
    transport::isolate_codex(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    gate.check()?;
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
    let (ws, _) = client_with_config("ws://localhost/rpc", pipe, Some(config()))
        .map_err(|_| anyhow::anyhow!("proxy upgrade failed"))?;
    Ok(ws)
}

fn reserve_on_caller(tx: &mpsc::Sender<Event>, deadline: Instant) -> bool {
    let (confirm, response) = mpsc::channel();
    tx.send(Event::Reserve(confirm)).is_ok()
        && response.recv_timeout(deadline.saturating_duration_since(Instant::now())) == Ok(true)
}

/// The caller supplies an authenticated hook's turn ID and a final, atomic
/// reservation on its own thread. Never accept a body, remote URL or resume flag.
pub fn steer(
    root: &Path,
    peer: Peer,
    expected_turn: &str,
    ids: &[String],
    timeout: Duration,
    reserve: impl FnOnce() -> bool,
) -> Outcome {
    if peer.host != Host::Codex
        || peer.id.is_nil()
        || timeout.is_zero()
        || expected_turn.is_empty()
        || expected_turn.len() > 128
        || !expected_turn
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || ids.is_empty()
        || ids.len() > 50
        || !desktop_project::matches_root(root, root)
    {
        return Outcome::Unavailable;
    }
    let Ok(cue) = transport::hint(root, peer, ids) else {
        return Outcome::Unavailable;
    };
    let gate = Arc::new(Gate {
        deadline: Instant::now() + timeout.min(Duration::from_secs(20)),
        state: AtomicU8::new(READING),
    });
    let root = root.to_path_buf();
    let turn = expected_turn.to_owned();
    let (tx, rx) = mpsc::channel();
    let worker = gate.clone();
    if std::thread::Builder::new()
        .spawn(move || {
            let deadline = worker.deadline;
            if let Ok(mut ws) = connect(worker, &tx)
                && let Ok(outcome) = exchange(&mut ws, &root, peer, &turn, &cue, || {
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
    supervise(&gate, rx, reserve)
}

fn supervise(gate: &Gate, rx: mpsc::Receiver<Event>, reserve: impl FnOnce() -> bool) -> Outcome {
    // The supervising thread owns the proxy while the worker blocks on I/O.
    // Dropping it closes the pipe on timeout; the gate prevents late writes.
    let mut _proxy = None;
    let mut authorize = Some(reserve);
    loop {
        match rx.recv_timeout(gate.deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Spawned(child)) => _proxy = Some(child),
            Ok(Event::Reserve(confirm)) => {
                if gate.check().is_err()
                    || !authorize.take().is_some_and(|f| f())
                    || gate.check().is_err()
                    || confirm.send(true).is_err()
                {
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
        let outcome = exchange(
            &mut client,
            Path::new(ROOT),
            peer,
            TURN,
            "mailbox notice",
            reserve,
        )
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
                let allowed = reserve_on_caller(&tx, deadline);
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
                granted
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
