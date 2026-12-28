//! Managed turns and fresh, independently resumable desktop chats.
//! Codex input travels over stdio. The desktop path never resumes existing chats.
use crate::{
    desktop_project::{self, Project},
    identity::{Host, Peer},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

#[path = "provider_usage.rs"]
mod provider_usage;
pub use provider_usage::{Usage, measure};

const MAX_FRAME: u64 = 4 * 1024 * 1024;
const MAX_STREAM: u64 = 32 * 1024 * 1024;
const MAX_TEXT: usize = 256 * 1024;
// Only dedicated threads created with this tag opt in to the archive lifecycle.
// Older "hiai" threads and user chats must never be archived implicitly.
const TEAM_SOURCE: &str = "hiai.team";
const DESKTOP_SOURCE: &str = "hiai.desktop";
const TEXT_ONLY: &str = "Answer from the provided text and this conversation only. No tools, shell commands, file access, network calls, delegation or edits. Return the answer directly.";

fn require_project_id(id: &str) -> Result<()> {
    ensure!(
        !matches!(id, "" | "." | "..")
            && id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "Codex 项目 ID 无效"
    );
    Ok(())
}

fn project_row(value: &Value) -> Result<Project> {
    let id = value["id"].as_str().context("Codex 项目缺少 id")?;
    require_project_id(id)?;
    let name = value["name"].as_str().context("Codex 项目缺少 name")?;
    let roots = value["roots"]
        .as_array()
        .context("Codex 项目缺少 roots")?
        .iter()
        .map(|entry| {
            let path = PathBuf::from(entry["path"].as_str().context("Codex 项目根缺少 path")?);
            ensure!(path.is_absolute(), "Codex 项目根不是绝对路径");
            Ok(path)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Project {
        id: id.to_owned(),
        name: name.to_owned(),
        roots,
    })
}

// Stable FNV-1a over a domain-separated project identity. This is a request
// key, not an authority: always validate the returned project independently.
fn project_key(root: &str, name: &str) -> String {
    let mut h = 0x6c62272e07bb014262b821756295c58du128;
    let root = if cfg!(windows) {
        root.replace('\\', "/").to_lowercase()
    } else {
        root.to_owned()
    };
    for byte in b"hiai.codex.project.v1\0"
        .iter()
        .copied()
        .chain(root.bytes())
        .chain([0])
        .chain(name.bytes())
    {
        h = (h ^ byte as u128).wrapping_mul(0x1000000000000000000013b);
    }
    let mut bytes = h.to_be_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn plain(path: &Path, directory: bool) -> Result<()> {
    let md = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "托管锁路径不可使用重解析点"
        );
    }
    ensure!(
        !md.is_symlink() && if directory { md.is_dir() } else { md.is_file() },
        "托管锁路径不可使用链接或特殊文件"
    );
    Ok(())
}

// Reject contention immediately. A queued retry could run long after its caller gave up.
fn lock_peer(root: &Path, peer: Peer) -> Result<File> {
    let state = root.join(".hiai");
    plain(&state, true)?;
    let dir = state.join("managed");
    match fs::create_dir(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    plain(&dir, true)?;
    let path = dir.join(format!("{}-{}.lock", peer.host.as_str(), peer.id));
    if path.try_exists()? || path.is_symlink() {
        plain(&path, false)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    lock.try_lock()
        .context("该托管会话正被使用或无法取得独占锁")?;
    Ok(lock)
}

fn host_dir(root: &Path) -> Result<String> {
    let path = root.to_str().context("工作目录不是 Unicode")?;
    #[cfg(windows)]
    if let Some(dos) = path.strip_prefix(r"\\?\") {
        return Ok(match dos.strip_prefix("UNC\\") {
            Some(share) => format!(r"\\{share}"),
            None => dos.to_owned(),
        });
    }
    Ok(path.to_owned())
}

fn child_command(host: Host, session: Option<Peer>, root: &Path) -> Result<Command> {
    let mut cmd = match host {
        Host::Codex => {
            let mut c = crate::transport::codex()?;
            c.args(["app-server", "--stdio"]);
            c
        }
        Host::AgyCli => {
            let mut c = Command::new(if cfg!(windows) { "agy.exe" } else { "agy" });
            c.args([
                "--no-server",
                "--mode",
                "plan",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]);
            if let Some(peer) = session {
                c.arg("--conversation").arg(peer.id.to_string());
            }
            c
        }
        _ => bail!("仅允许 Codex 和 AGY CLI 作为托管成员"),
    };
    clear_origin(&mut cmd);
    cmd.env_remove("ANTIGRAVITY_CSRF_TOKEN")
        .env_remove("ANTIGRAVITY_LS_ADDRESS");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd.env("HIAI_MANAGED_SESSION", "1")
        .current_dir(host_dir(root)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(cmd)
}

/// Discard parent identities without removing a verified AgentAPI endpoint.
pub(crate) fn clear_origin(cmd: &mut Command) {
    for key in [
        "HIAI_MANAGED_SESSION",
        "HIAI_DESKTOP_CREATOR",
        "HIAI_CODEX_WAKE_ID",
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "CODEX_TOOL_CALL_ID",
        "CODEX_MCP_PARENT_BINDING",
        "CODEX_MCP_PARENT_PID",
        "CODEX_APP_TOOLS_PIPE_PATH",
        // Let initialize.clientInfo identify HIAI, independent of the caller.
        "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
        "AGY_CONVERSATION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_SESSION_ID",
        "ANTIGRAVITY_AGENT_ID",
        "ANTIGRAVITY_PARENT_CONVERSATION_ID",
        "GEMINI_CONVERSATION_ID",
    ] {
        cmd.env_remove(key);
    }
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait_timeout(Duration::from_secs(1));
        }
    }
}

fn start(
    host: Host,
    session: Option<Peer>,
    root: &Path,
    deadline: Instant,
    desktop: bool,
) -> Result<Running> {
    // Desktop package discovery may itself launch a helper. Keep the caller's
    // deadline in force before any prompt is passed to the provider process.
    let dir = root.to_path_buf();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let result = child_command(host, session, &dir).and_then(|mut command| {
            if desktop {
                command.env_remove("HIAI_MANAGED_SESSION");
                // Identify SessionEnd from this short-lived creator only.
                // The user's desktop is opened separately by the workbench.
                command.env("HIAI_DESKTOP_CREATOR", "1");
            }
            ensure!(Instant::now() < deadline, "托管宿主启动超时");
            command
                .spawn()
                .map(Running)
                .with_context(|| format!("启动 {} 失败", host.as_str()))
        });
        let _ = tx.send(result);
    })?;
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .context("托管宿主启动超时或中断")?
}

pub fn exchange(
    root: &Path,
    host: Host,
    session: Option<Peer>,
    prompt: &str,
    timeout: Duration,
) -> Result<(Peer, String)> {
    exchange_tracked(root, host, session, prompt, timeout, |_| Ok(()))
}

/// Record a validated native ID even if the subsequent model turn fails.
/// The callback runs once on this caller's thread. It must use bounded I/O.
/// The provider reader cannot continue until the caller acknowledges its ID.
pub fn exchange_tracked(
    root: &Path,
    host: Host,
    session: Option<Peer>,
    prompt: &str,
    timeout: Duration,
    on_session: impl FnOnce(Peer) -> Result<()> + Send + 'static,
) -> Result<(Peer, String)> {
    run_exchange(root, host, session, prompt, timeout, on_session, None)
}

/// Create exactly one persistent Codex desktop conversation. The caller supplies
/// the initial no-tool greeting, and opens the first-party deep link separately.
pub fn new_desktop_codex(
    root: &Path,
    project_id: &str,
    title: &str,
    prompt: &str,
    timeout: Duration,
    on_session: impl FnOnce(Peer) -> Result<()> + Send + 'static,
) -> Result<(Peer, String)> {
    require_project_id(project_id)?;
    ensure!(
        !title.trim().is_empty() && title.len() <= 1024 && !title.chars().any(char::is_control),
        "桌面会话标题无效"
    );
    run_exchange(
        root,
        Host::Codex,
        None,
        prompt,
        timeout,
        on_session,
        Some((project_id.to_owned(), title.trim().to_owned())),
    )
}

/// Inspect only the specific, already recorded desktop ID. Do not attach a
/// writer, run a turn or ask the server to change the thread's archive state.
pub fn verify_desktop_codex(root: &Path, peer: Peer, timeout: Duration) -> Result<()> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "需要 Codex 桌面会话 ID"
    );
    desktop_rpc(root, timeout, move |io, root| io.verify_desktop(root, peer))
}

/// Resolve a unique project, leaving absent projects and all chats untouched.
pub fn find_codex_project(root: &Path, name: &str, timeout: Duration) -> Result<Option<String>> {
    ensure!(
        !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control),
        "Codex 项目名称无效"
    );
    let name = name.to_owned();
    desktop_rpc(root, timeout, move |io, root| io.find_project(root, &name))
}

pub fn ensure_codex_project(root: &Path, name: &str, timeout: Duration) -> Result<String> {
    ensure!(
        !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control),
        "Codex 项目名称无效"
    );
    let name = name.to_owned();
    desktop_rpc(root, timeout, move |io, root| {
        io.ensure_project(root, &name)
    })
}

pub fn link_codex_project(
    root: &Path,
    peer: Peer,
    project_id: &str,
    timeout: Duration,
) -> Result<()> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "需要 Codex 桌面会话 ID"
    );
    require_project_id(project_id)?;
    let project_id = project_id.to_owned();
    desktop_rpc(root, timeout, move |io, root| {
        io.link_project(root, peer, &project_id)
    })
}

/// A display check/sync must never change the canonical project assignment.
pub fn check_codex_project(
    root: &Path,
    peer: Peer,
    project_id: &str,
    timeout: Duration,
) -> Result<Project> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "需要原生 Codex 会话"
    );
    require_project_id(project_id)?;
    let project_id = project_id.to_owned();
    desktop_rpc(root, timeout, move |io, root| {
        io.membership(root, peer, &project_id, false)
    })
}

fn desktop_rpc<T: Send + 'static>(
    root: &Path,
    timeout: Duration,
    op: impl FnOnce(&mut Wire<BufReader<ChildStdout>, ChildStdin>, &Path) -> Result<T> + Send + 'static,
) -> Result<T> {
    ensure!(!timeout.is_zero(), "Codex 核验时间不足");
    let deadline = Instant::now() + timeout.min(Duration::from_secs(20));
    let root = root.canonicalize().context("Codex 项目目录无效")?;
    ensure!(root.is_dir(), "Codex 项目目录无效");
    let mut child = start(Host::Codex, None, &root, deadline, true)?;
    ensure!(Instant::now() < deadline, "Codex 桌面核验超时");
    let input = child.0.stdin.take().context("缺少宿主输入")?;
    let output = child.0.stdout.take().context("缺少宿主输出")?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let mut io = Wire::new(BufReader::new(output), input);
        let result = op(&mut io, &root);
        drop(io);
        let _ = tx.send(result);
    })?;
    let result = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .context("Codex 桌面核验超时或中止")?;
    let grace = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(1));
    if !grace.is_zero() {
        let _ = child.0.wait_timeout(grace);
    }
    result
}

fn run_exchange(
    root: &Path,
    host: Host,
    session: Option<Peer>,
    prompt: &str,
    timeout: Duration,
    on_session: impl FnOnce(Peer) -> Result<()> + Send + 'static,
    desktop: Option<(String, String)>,
) -> Result<(Peer, String)> {
    ensure!(
        desktop.is_none() || (host == Host::Codex && session.is_none()),
        "桌面创建不能续接已有会话"
    );
    ensure!(
        !prompt.trim().is_empty() && prompt.len() <= MAX_TEXT,
        "提示文本为空或过长"
    );
    ensure!(
        session.is_none_or(|p| p.host == host && !p.id.is_nil()),
        "托管会话身份不匹配"
    );
    ensure!(
        matches!(host, Host::Codex | Host::AgyCli),
        "仅允许 Codex 和 AGY CLI 作为托管成员"
    );
    let deadline = Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .context("无效超时时间")?;
    let root = root.canonicalize().context("无法定位托管项目")?;
    if let Some(peer) = session {
        ensure!(
            crate::identity::detect(None)? != Some(peer),
            "不能将当前调用方作为托管会话续接"
        );
    }
    let _guard = session.map(|p| lock_peer(&root, p)).transpose()?;
    let mut child = start(host, session, &root, deadline, desktop.is_some())?;
    ensure!(Instant::now() < deadline, "托管宿主启动超时");
    let input = child.0.stdin.take().context("缺少宿主输入")?;
    let output = child.0.stdout.take().context("缺少宿主输出")?;
    let prompt = prompt.to_owned();
    let (tx, rx) = mpsc::sync_channel(1);
    let (exited, stopped) = mpsc::sync_channel(1);
    // The I/O worker does not inherit the requesting thread's measurement.
    let usage = provider_usage::capture();
    // Read and write on the worker so blocked pipes also honor the outer deadline.
    let worker = thread::Builder::new().spawn(move || {
        let ids = tx.clone();
        let mut io = Wire::new(BufReader::new(output), input)
            .metered(usage)
            .tracked(move |peer| {
                let (ack, gate) = mpsc::sync_channel(1);
                ids.send(ExchangeEvent::Opened(peer, ack))
                    .context("会话登记已中止")?;
                gate.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .context("等待会话登记超时或中止")
            });
        let result = if let Some((project_id, title)) = &desktop {
            io.desktop_codex(&root, project_id, title, &prompt)
        } else if host == Host::Codex {
            io.codex(&root, session, &prompt)
        } else {
            io.agy(&root, session, &prompt)
        };
        // Report the completed model turn before optional cleanup. A stalled
        // archive must not turn a delivered message into an ambiguous timeout.
        let _ = tx.send(ExchangeEvent::Finished(result));
        if desktop.is_none()
            && let Err(err) = io.park_completed_role()
        {
            eprintln!("HIAI: 托管会话未能归档，后续可能被占用，未重发。{err}");
        }
        drop(io);
        let _ = exited.send(());
    })?;
    let answer = collect(rx, deadline, on_session);
    // A terminal protocol result is definitive. Some servers take longer to shut down.
    let grace = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(3));
    if answer.is_ok() && !grace.is_zero() {
        let _ = child.0.wait_timeout(grace);
    }
    // Stop the child before draining its pipe worker. A leaked inherited pipe
    // cannot delay the caller indefinitely or trigger a late note_session.
    drop(child);
    if stopped.recv_timeout(Duration::from_secs(1)).is_ok() {
        let _ = worker.join();
    }
    answer
}

enum ExchangeEvent {
    Opened(Peer, mpsc::SyncSender<()>),
    Finished(Result<(Peer, String)>),
}

fn collect(
    rx: mpsc::Receiver<ExchangeEvent>,
    deadline: Instant,
    on_session: impl FnOnce(Peer) -> Result<()>,
) -> Result<(Peer, String)> {
    let mut save = Some(on_session);
    loop {
        let event = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        match event {
            Ok(ExchangeEvent::Opened(peer, ack)) => {
                ensure!(Instant::now() < deadline, "会话登记前超时，未重试");
                save.take().context("收到重复会话登记")?(peer)?;
                ensure!(Instant::now() < deadline, "会话登记超时，未重试");
                ack.send(()).context("登记后托管通信中断")?;
            }
            Ok(ExchangeEvent::Finished(answer)) => return answer,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                bail!("托管会话等待超时，执行状态未确认，未自动重试")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("托管通信意外中断"),
        }
    }
}

struct Wire<R, W> {
    reader: R,
    writer: Option<W>,
    remaining: u64,
    on_session: Option<Box<dyn FnOnce(Peer) -> Result<()> + Send>>,
    completed_role: Option<Peer>,
    usage: Option<provider_usage::Collector>,
}

fn peer_id(host: Host, raw: &Value, expected: Option<Peer>) -> Result<Peer> {
    let actual = Peer::new(host, raw.as_str().context("宿主未返回会话 ID")?)?;
    ensure!(
        expected.is_none_or(|p| p == actual),
        "宿主返回了不同的会话，拒绝继续"
    );
    Ok(actual)
}
fn text(v: &Value) -> Result<String> {
    let t = v.as_str().unwrap_or_default().trim();
    ensure!(
        !t.is_empty() && t.len() <= MAX_TEXT,
        "宿主最终答复为空或过长"
    );
    ensure!(
        !transport_echo(t),
        "宿主仅返回 HIAI 通知、调用命令或传输回执"
    );
    Ok(t.to_string())
}

// Do not treat a hook reminder or an echoed command receipt as a model answer.
fn transport_echo(t: &str) -> bool {
    let line = t
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if line.starts_with("[hiai]") || line.starts_with("hiai waiting ") || line.starts_with("hiai: ")
    {
        return true;
    }
    let cli = line.starts_with("hiai ")
        || line.starts_with("hiai.exe ")
        || line.starts_with(r".\hiai.exe ")
        || (line.starts_with("& ") && line.contains("hiai.exe"));
    if cli
        && [
            " --project ",
            " --as ",
            " read ",
            " reply ",
            " ask ",
            " send ",
        ]
        .iter()
        .any(|op| line.contains(op))
    {
        return true;
    }
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return v.get("reply_command").is_some()
            || v.get("continue_command").is_some()
            || (v["route"].is_string()
                && v["id"].is_string()
                && v["sender"].is_string()
                && v["to"].is_string())
            || (v["address"].is_string() && v["project"].is_string());
    }
    false
}

impl<R: BufRead, W: Write> Wire<R, W> {
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer: Some(writer),
            remaining: MAX_STREAM,
            on_session: None,
            completed_role: None,
            usage: None,
        }
    }
    fn metered(mut self, usage: Option<provider_usage::Collector>) -> Self {
        self.usage = usage;
        self
    }
    fn tracked(mut self, f: impl FnOnce(Peer) -> Result<()> + Send + 'static) -> Self {
        self.on_session = Some(Box::new(f));
        self
    }
    fn confirmed(&mut self, peer: Peer) -> Result<()> {
        if let Some(f) = self.on_session.take() {
            f(peer).context("托管会话登记未完成")?;
        }
        Ok(())
    }
    fn send(&mut self, v: Value) -> Result<()> {
        let out = self.writer.as_mut().context("输入流已关闭")?;
        serde_json::to_writer(&mut *out, &v).map_err(|_| anyhow::anyhow!("写入宿主协议失败"))?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    }
    fn recv(&mut self) -> Result<Value> {
        loop {
            let mut bytes = Vec::new();
            let read = self
                .reader
                .by_ref()
                .take(self.remaining.min(MAX_FRAME) + 1)
                .read_until(b'\n', &mut bytes)? as u64;
            ensure!(read > 0, "宿主在最终事件前关闭连接");
            ensure!(
                read <= MAX_FRAME && read <= self.remaining,
                "宿主输出超出限制"
            );
            self.remaining -= read;
            if bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|_| anyhow::anyhow!("宿主返回无效 JSON 行"))?;
            ensure!(v.is_object(), "宿主事件格式无效");
            if let (Some(id), Some(_)) = (v.get("id"), v.get("method")) {
                // Reject every server request, including permission and tool callbacks.
                self.send(
                    json!({"id":id,"error":{"code":-32601,"message":"Unsupported request"}}),
                )?;
                continue;
            }
            if let Some(usage) = self.usage.as_mut() {
                usage.observe(&v);
            }
            return Ok(v);
        }
    }
    fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        if method == "turn/start"
            && let Some(usage) = self.usage.as_mut()
        {
            usage.submitted();
        }
        loop {
            let mut v = self.recv()?;
            if v["id"] != id {
                continue;
            }
            if v["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("already has an active writer"))
            {
                bail!(
                    "Codex 会话正由其他进程写入，未接管。请释放该会话后重试，或在角色信息中单独重建。"
                )
            }
            ensure!(
                v.get("error").is_none() && v["result"].is_object(),
                "Codex {method} 请求失败"
            );
            return Ok(v["result"].take());
        }
    }

    fn agy(&mut self, root: &Path, session: Option<Peer>, prompt: &str) -> Result<(Peer, String)> {
        self.send(
            json!({"event":"user","message":{"content":format!("{TEXT_ONLY}\n\n{prompt}")}}),
        )?;
        if let Some(usage) = self.usage.as_mut() {
            usage.submitted();
        }
        self.writer.take();
        let mut expected = session;
        loop {
            let frame = self.recv()?;
            if frame["event"] == "init" {
                // Older CLI streams may omit init.cwd or even init. In that case
                // use the pinned child cwd and the verified conversation ID.
                if let Some(cwd) = frame["init"].get("cwd") {
                    check_cwd(cwd, root)?;
                }
                if let Some(id) = frame
                    .get("conversation_id")
                    .filter(|id| !id.is_null() && *id != "")
                {
                    let peer = peer_id(Host::AgyCli, id, expected)?;
                    self.confirmed(peer)?;
                    expected = Some(peer);
                }
            } else if frame["event"] == "step_update" {
                if let Some(usage) = self.usage.as_mut() {
                    usage.agy_step(expected, &frame);
                }
            } else if frame["event"] == "result" {
                let result = &frame["result"];
                let peer = peer_id(Host::AgyCli, &result["conversation_id"], expected)?;
                if let Some(usage) = self.usage.take() {
                    usage.agy_result(peer, &frame);
                }
                // Missing init is legal for some versions. Keep validating the
                // result ID even if the callback already ran during init.
                self.confirmed(peer)?;
                ensure!(result["status"] == "SUCCESS", "AGY CLI 未完成本轮");
                for denied in [&frame["denied_actions"], &result["denied_actions"]] {
                    ensure!(
                        denied.is_null() || denied.as_array().is_some_and(Vec::is_empty),
                        "AGY CLI 存在被拒绝的工具操作，结果不完整"
                    );
                }
                return Ok((peer, text(&result["response"])?));
            }
        }
    }

    // The Desktop can load idle, unarchived sessions and claim their writer.
    // Select only the registered ID. Never infer archive state from a path or
    // unarchive a conversation just because another process holds the lock.
    fn restore_role(&mut self, root: &Path, peer: Peer) -> Result<()> {
        let id = peer.id.to_string();
        let listing = self.call(
            6,
            "thread/list",
            json!({"includedThreadIds":[id],"archived":true,"limit":1}),
        )?;
        let rows = listing["data"].as_array().context("缺少 Codex 归档状态")?;
        if rows.is_empty() {
            return Ok(());
        }
        ensure!(
            rows.len() == 1 && rows[0]["id"] == id,
            "Codex 归档查询返回了其他会话"
        );
        let restored = self.call(7, "thread/unarchive", json!({"threadId":id}))?;
        let thread = &restored["thread"];
        check_thread(thread, root, Some(peer))?;
        ensure!(dedicated_role(thread), "恢复的 Codex 会话来源不符");
        Ok(())
    }

    fn park_completed_role(&mut self) -> Result<()> {
        let Some(peer) = self.completed_role.take() else {
            return Ok(());
        };
        let id = peer.id.to_string();
        // Archiving a parent can also archive its descendants. Never do that
        // when another client has expanded a dedicated role into a tree.
        let children = self.call(8, "thread/list", json!({
            "ancestorThreadId":id,"archived":false,"limit":1,"useStateDbOnly":true,
            "sourceKinds":["subAgent","subAgentReview","subAgentCompact","subAgentThreadSpawn","subAgentOther"]
        }))?;
        ensure!(
            children["data"].as_array().is_some_and(Vec::is_empty)
                && children["nextCursor"].is_null(),
            "无法确认该角色没有其他子会话"
        );
        self.call(9, "thread/archive", json!({"threadId":id}))?;
        Ok(())
    }

    fn initialize_codex(&mut self) -> Result<()> {
        self.call(
            1,
            "initialize",
            json!({
                "clientInfo":{"name":"hiai","title":"HIAI","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true}
            }),
        )?;
        self.send(json!({"method":"initialized","params":{}}))
    }

    /// Name and root collisions can occur on any page. The read-only verification
    /// path shares this lookup, but never falls through to project/create.
    fn project_rows(&mut self) -> Result<Vec<Project>> {
        use std::collections::BTreeSet;
        let mut rows = Vec::new();
        let mut cursors = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut args = json!({"limit":100});
        loop {
            ensure!(cursors.len() < 512, "Codex 项目分页过多，拒绝判断为未创建");
            let list = self.call(100 + cursors.len() as u64, "project/list", args.clone())?;
            for entry in list["data"].as_array().context("Codex 项目列表无效")? {
                let project = project_row(entry)?;
                ensure!(ids.insert(project.id.clone()), "Codex 项目分页出现重复 ID");
                rows.push(project);
            }
            match list.get("nextCursor") {
                Some(Value::Null) => break,
                Some(Value::String(cursor)) if !cursor.is_empty() && cursor.len() <= 16384 => {
                    ensure!(cursors.insert(cursor.clone()), "Codex 项目分页游标重复");
                    args["cursor"] = json!(cursor);
                }
                _ => bail!("Codex 项目分页未结束或游标无效"),
            }
        }
        // A later page can expose a collision even after an apparent hit.
        Ok(rows)
    }

    fn find_project(&mut self, root: &Path, name: &str) -> Result<Option<String>> {
        self.initialize_codex()?;
        desktop_project::select(root, name, &self.project_rows()?)
    }

    fn ensure_project(&mut self, root: &Path, name: &str) -> Result<String> {
        if let Some(id) = self.find_project(root, name)? {
            return Ok(id);
        }
        let path = host_dir(root)?;
        let result = self.call(
            700,
            "project/create",
            json!({
                "name":name,"roots":[{"path":path}],"idempotencyKey":project_key(&path,name)
            }),
        )?;
        let project = project_row(&result["project"])?;
        desktop_project::select(root, name, &[project])?.context("新建 Codex 项目与请求不一致")
    }

    fn link_project(&mut self, root: &Path, peer: Peer, project_id: &str) -> Result<()> {
        self.membership(root, peer, project_id, true).map(drop)
    }
    fn membership(
        &mut self,
        root: &Path,
        peer: Peer,
        project_id: &str,
        allow_link: bool,
    ) -> Result<Project> {
        self.initialize_codex()?;
        // Both snapshots must represent exactly the same ordered project.
        // Existing, user-added workspaces may be inspected but never granted
        // to a new conversation or used to repair a project association.
        let select = |rows: &[Project]| -> Result<Project> {
            if allow_link {
                let name = desktop_project::name(root)?;
                ensure!(
                    desktop_project::select(root, &name, rows)?.as_deref() == Some(project_id),
                    "Codex 项目关联仅允许唯一同名、同 ID 的单根项目"
                );
            }
            desktop_project::select_existing(root, project_id, rows)
        };
        let listed = select(&self.project_rows()?)?;
        let project = self.call(3, "project/read", json!({"projectId":project_id}))?;
        let row = select(&[project_row(&project["project"])?])?;
        ensure!(
            desktop_project::same_project(&listed, &row),
            "Codex 项目身份或工作区顺序在核验期间发生变化，拒绝继续"
        );
        // thread/read alone can also return an archived thread. Require a
        // positive hit in the unarchived index, filtered before pagination.
        let indexed = self.call(
            13,
            "thread/list",
            json!({
                "includedThreadIds":[peer.id.to_string()],"archived":false,"limit":1,
                "useStateDbOnly":true,"sourceKinds":["cli","vscode","exec","appServer","unknown"]
            }),
        )?;
        let entries = indexed["data"].as_array().context("Codex 未提供会话索引")?;
        ensure!(
            entries.len() == 1 && indexed.get("nextCursor") == Some(&Value::Null),
            "无法在未归档的 Codex 索引中确认唯一会话，拒绝更改归属"
        );
        let entry = &entries[0];
        // Some Windows releases explicitly return null in the state-only
        // index. Missing or conflicting sources are not that known variant.
        if entry.get("threadSource") == Some(&Value::Null) {
            check_desktop_fields(entry, root, peer)?;
        } else {
            check_desktop_identity(entry, root, peer)?;
        }
        let read = json!({"threadId":peer.id.to_string(),"includeTurns":false});
        let before = self.call(2, "thread/read", read.clone())?;
        let thread = &before["thread"];
        check_desktop_identity(thread, root, peer)?;
        ensure!(
            entry.get("projectId") == thread.get("projectId"),
            "Codex 索引与会话元数据的项目归属不一致，拒绝更改"
        );
        match thread.get("projectId") {
            Some(Value::String(id)) if id == project_id => return Ok(row),
            Some(Value::Null) if allow_link => {}
            _ => bail!("Codex 会话已属于其他项目或未明确返回项目状态，拒绝移动"),
        }
        let updated = self.call(
            11,
            "thread/metadata/update",
            json!({"threadId":peer.id.to_string(),"projectId":project_id}),
        )?;
        check_desktop_identity(&updated["thread"], root, peer)?;
        ensure!(
            updated["thread"]["projectId"] == project_id,
            "Codex 项目归属更新结果不符"
        );
        let after = self.call(12, "thread/read", read)?;
        check_desktop_identity(&after["thread"], root, peer)?;
        ensure!(
            after["thread"]["projectId"] == project_id,
            "Codex 项目归属回读不符"
        );
        Ok(row)
    }

    fn desktop_codex(
        &mut self,
        root: &Path,
        project_id: &str,
        title: &str,
        prompt: &str,
    ) -> Result<(Peer, String)> {
        require_project_id(project_id)?;
        self.initialize_codex()?;
        let opened = self.call(
            4,
            "thread/start",
            json!({
                "cwd":host_dir(root)?, "ephemeral":false, "threadSource":DESKTOP_SOURCE,"projectId":project_id
            }),
        )?;
        let thread = &opened["thread"];
        let peer = check_thread(thread, root, None)?;
        ensure!(
            thread["parentThreadId"].is_null()
                && thread["attachedToThreadId"].is_null()
                && thread["forkedFromId"].is_null()
                && (thread["threadSource"].is_null() || thread["threadSource"] == DESKTOP_SOURCE),
            "Codex 返回的不是独立桌面会话"
        );
        self.confirmed(peer)?;
        ensure!(
            thread["projectId"] == project_id,
            "Codex 新会话未确认目标项目，已记录 ID，未发送问候"
        );
        let answer = self.codex_turn(peer, prompt, false)?;
        // The first completed user turn makes the rollout addressable by name.
        self.call(
            10,
            "thread/name/set",
            json!({"threadId":peer.id.to_string(),"name":title}),
        )?;
        Ok(answer)
    }

    fn verify_desktop(&mut self, root: &Path, peer: Peer) -> Result<()> {
        self.initialize_codex()?;
        let response = self.call(
            2,
            "thread/read",
            json!({"threadId":peer.id.to_string(),"includeTurns":false}),
        )?;
        check_desktop_identity(&response["thread"], root, peer)
    }

    fn codex(
        &mut self,
        root: &Path,
        session: Option<Peer>,
        prompt: &str,
    ) -> Result<(Peer, String)> {
        self.initialize_codex()?;
        let mut params = json!({
            "sandbox":"read-only","approvalPolicy":"never","developerInstructions":TEXT_ONLY,
            "config":{"web_search":"disabled","features":{"shell_tool":false}}
        });
        let mut dedicated = session.is_none();
        let method = if let Some(peer) = session {
            let id = peer.id.to_string();
            let info = self.call(
                2,
                "thread/read",
                json!({"threadId":id,"includeTurns":false}),
            )?;
            check_thread(&info["thread"], root, session)?;
            let last = self.call(
                3,
                "thread/turns/list",
                json!({"threadId":id,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"}),
            )?;
            let turns = last["data"].as_array().context("缺少 Codex 轮次信息")?;
            ensure!(turns.iter().all(terminal), "拒绝续接未结束的 Codex 轮次");
            if let Some(usage) = self.usage.as_mut() {
                usage.resuming(peer, turns.first().and_then(|t| t["id"].as_str()));
            }
            dedicated = dedicated_role(&info["thread"]);
            if dedicated {
                self.restore_role(root, peer)?;
            }
            params["threadId"] = json!(id);
            params["excludeTurns"] = json!(true);
            "thread/resume"
        } else {
            params["ephemeral"] = json!(false);
            // Identify these as integration-managed threads rather than new user chats.
            params["threadSource"] = json!(TEAM_SOURCE);
            params["cwd"] = json!(host_dir(root)?);
            "thread/start"
        };
        let opened = self.call(4, method, params)?;
        let peer = check_thread(&opened["thread"], root, session)?;
        ensure!(
            opened["sandbox"]["type"] == "readOnly",
            "Codex 未确认只读沙箱"
        );
        ensure!(
            opened["approvalPolicy"] == "never",
            "Codex 未确认免交互审批策略"
        );
        self.confirmed(peer)?;
        let park = dedicated && dedicated_role(&opened["thread"]);
        ensure!(
            !dedicated || session.is_none() || park,
            "Codex 续接会话来源不符"
        );
        self.codex_turn(peer, prompt, park)
    }

    fn codex_turn(&mut self, peer: Peer, prompt: &str, park: bool) -> Result<(Peer, String)> {
        let id = peer.id.to_string();
        if let Some(usage) = self.usage.as_mut() {
            usage.target(peer);
        }
        let started = self.call(
            5,
            "turn/start",
            json!({"threadId":id,"input":[{"type":"text","text":prompt,"text_elements":[]}]}),
        )?;
        let turn = started["turn"]["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("缺少 Codex 轮次 ID")?;
        if let Some(usage) = self.usage.as_mut() {
            usage.turn(turn);
        }
        let mut answer = None;
        loop {
            let frame = self.recv()?;
            let params = &frame["params"];
            if params["threadId"] != id {
                continue;
            }
            if frame["method"] == "item/completed" && params["turnId"] == turn {
                let item = &params["item"];
                if item["type"] == "agentMessage" && item["phase"] != "commentary" {
                    answer = Some(text(&item["text"])?);
                }
            } else if frame["method"] == "turn/completed" && params["turn"]["id"] == turn {
                self.usage = None;
                ensure!(
                    params["turn"]["status"] == "completed",
                    "Codex 轮次失败或中断"
                );
                self.completed_role = park.then_some(peer);
                return Ok((peer, answer.context("Codex 缺少最终答复")?));
            }
        }
    }
}

fn check_desktop_identity(thread: &Value, root: &Path, peer: Peer) -> Result<()> {
    ensure!(
        thread["threadSource"] == DESKTOP_SOURCE,
        "Codex 桌面会话来源不符或未确认"
    );
    check_desktop_fields(thread, root, peer)
}

fn check_desktop_fields(thread: &Value, root: &Path, peer: Peer) -> Result<()> {
    peer_id(Host::Codex, &thread["id"], Some(peer))?;
    ensure!(
        thread["archived"] != true && thread["archivedAt"].is_null(),
        "无法使用已归档的 Codex 桌面会话"
    );
    ensure!(
        thread["cwd"]
            .as_str()
            .is_some_and(|path| desktop_project::matches_root(root, Path::new(path))),
        "Codex 桌面会话工作目录不一致"
    );
    ensure!(thread["ephemeral"] == false, "无法确认持久的 HIAI 桌面会话");
    ensure!(
        thread["parentThreadId"].is_null()
            && thread["attachedToThreadId"].is_null()
            && thread["forkedFromId"].is_null(),
        "不是独立桌面会话"
    );
    Ok(())
}

fn dedicated_role(thread: &Value) -> bool {
    thread["threadSource"] == TEAM_SOURCE
        && thread["originator"] == "hiai"
        && thread["parentThreadId"].is_null()
        && thread["attachedToThreadId"].is_null()
        && thread["forkedFromId"].is_null()
}

fn terminal(turn: &Value) -> bool {
    matches!(
        turn["status"].as_str(),
        Some("completed" | "failed" | "interrupted")
    )
}
fn check_cwd(raw: &Value, root: &Path) -> Result<()> {
    let cwd = PathBuf::from(raw.as_str().context("缺少宿主工作目录")?);
    ensure!(
        cwd.is_absolute() && cwd.canonicalize().is_ok_and(|p| p == root),
        "拒绝跨项目托管会话"
    );
    Ok(())
}
fn check_thread(t: &Value, root: &Path, expected: Option<Peer>) -> Result<Peer> {
    let peer = peer_id(Host::Codex, &t["id"], expected)?;
    ensure!(t["ephemeral"] != true, "只允许持久 Codex 会话");
    check_cwd(&t["cwd"], root)?;
    ensure!(
        matches!(t["status"]["type"].as_str(), Some("idle" | "notLoaded")),
        "Codex 会话仍活动或未就绪"
    );
    ensure!(
        t["turns"]
            .as_array()
            .is_none_or(|turns| turns.iter().all(terminal)),
        "Codex 仍有未完成轮次"
    );
    Ok(peer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const ID: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    fn input(frames: &[Value]) -> Cursor<Vec<u8>> {
        Cursor::new(
            frames
                .iter()
                .map(|f| format!("{f}\n"))
                .collect::<String>()
                .into_bytes(),
        )
    }
    fn cwd() -> PathBuf {
        std::env::current_dir().unwrap().canonicalize().unwrap()
    }
    fn sample_thread() -> Value {
        json!({"id":ID,"cwd":host_dir(&cwd()).unwrap(),"ephemeral":false,"status":{"type":"idle"}})
    }
    #[test]
    fn child_environment_is_separate_and_uses_the_cli_session_argument() {
        let peer = Peer::new(Host::AgyCli, ID).unwrap();
        let cmd = child_command(Host::AgyCli, Some(peer), &cwd()).unwrap();
        let args = cmd
            .get_args()
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>();
        assert!(
            args.windows(2)
                .any(|a| a[0] == "--conversation" && a[1] == ID)
        );
        for key in [
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
            "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
            "AGY_CONVERSATION_ID",
            "ANTIGRAVITY_AGENT_ID",
        ] {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "HIAI_MANAGED_SESSION" && v.is_some_and(|v| v == "1"))
        );
        #[cfg(windows)]
        assert!(
            !cmd.get_current_dir()
                .unwrap()
                .to_string_lossy()
                .starts_with(r"\\?\")
        );
        assert!(child_command(Host::Operator, None, &cwd()).is_err());
        assert!(exchange(&cwd(), Host::AgyCli, None, "not sent", Duration::ZERO).is_err());
    }
    fn result_frames() -> Vec<Value> {
        vec![
            json!({"id":4,"result":{"thread":sample_thread(),"approvalPolicy":"never","sandbox":{"type":"readOnly"}}}),
            json!({"id":5,"result":{"turn":{"id":"t","status":"inProgress"}}}),
            json!({"method":"item/completed","params":{"threadId":OTHER,"turnId":"t","item":{"type":"agentMessage","text":"wrong peer"}}}),
            json!({"method":"item/completed","params":{"threadId":ID,"turnId":"old","item":{"type":"agentMessage","text":"wrong turn"}}}),
            json!({"method":"item/completed","params":{"threadId":ID,"turnId":"t","item":{"type":"agentMessage","phase":"commentary","text":"partial"}}}),
            json!({"method":"turn/completed","params":{"threadId":ID,"turn":{"id":"old","status":"failed"}}}),
            json!({"method":"item/completed","params":{"threadId":ID,"turnId":"t","item":{"type":"agentMessage","phase":"final_answer","text":"完整答复"}}}),
            json!({"method":"turn/completed","params":{"threadId":ID,"turn":{"id":"t","status":"completed"}}}),
        ]
    }
    fn sent(out: &[u8]) -> Vec<Value> {
        std::str::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn usage_sample(thread_id: &str, turn: &str, offset: u64, delta: u64) -> Value {
        let counts = |n: u64| {
            json!({"inputTokens":n*10,"outputTokens":n*4,"cachedInputTokens":n*2,
            "reasoningOutputTokens":n,"totalTokens":n*14})
        };
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":thread_id,"turnId":turn,
            "tokenUsage":{"last":counts(delta),"total":counts(offset+delta)}}})
    }

    #[test]
    fn usage_scopes_codex_notifications_and_excludes_resumed_history() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut events = vec![
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"thread":sample_thread()}}),
            json!({"id":3,"result":{"data":[{"id":"previous","status":"completed"}]}}),
            usage_sample(ID, "previous", 99, 1),
            result_frames()[0].clone(),
            usage_sample(ID, "t", 100, 2), // Before turn/start acknowledgement.
            result_frames()[1].clone(),
            usage_sample(ID, "t", 100, 2), // Repeated notification.
            usage_sample(ID, "previous", 99, 1),
            usage_sample(OTHER, "t", 0, 77),
            usage_sample(ID, "t", 102, 1),
        ];
        events.extend(result_frames().into_iter().skip(2));
        let mut out = Vec::new();
        let (answer, usage) = measure(|| {
            Wire::new(input(&events), &mut out)
                .metered(provider_usage::capture())
                .codex(&cwd(), Some(peer), "fixture")
        });
        assert_eq!(answer.unwrap().1, "完整答复");
        assert_eq!(
            usage,
            Usage {
                submitted: true,
                model_calls: None,
                input_tokens: Some(30),
                output_tokens: Some(12),
                cached_tokens: Some(6),
                reasoning_tokens: Some(3)
            }
        );
        assert_eq!(
            sent(&out)
                .iter()
                .filter(|v| v["method"] == "turn/start")
                .count(),
            1
        );
    }

    #[test]
    fn usage_rejects_partial_writes_and_preserves_observed_failed_turns() {
        struct Broken;
        impl std::io::Write for Broken {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let (r, stats) = measure(|| {
            Wire::new(input(&[]), Broken)
                .metered(provider_usage::capture())
                .agy(&cwd(), None, "not delivered")
        });
        assert!(r.is_err());
        assert_eq!(stats, Usage::default());
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = vec![json!({"id":1,"result":{}})];
        let (r, stats) = measure(|| {
            Wire::new(input(&frames), Vec::new())
                .metered(provider_usage::capture())
                .codex(&cwd(), None, "metadata only")
        });
        assert!(r.is_err());
        assert_eq!(stats, Usage::default());
        frames = vec![
            result_frames()[1].clone(),
            usage_sample(ID, "t", 0, 1),
            json!({"method":"turn/completed","params":{"threadId":ID,"turn":{"id":"t","status":"failed"}}}),
        ];
        let (r, stats) = measure(|| {
            Wire::new(input(&frames), Vec::new())
                .metered(provider_usage::capture())
                .codex_turn(peer, "submitted", false)
        });
        assert!(r.is_err() && stats.submitted);
        assert_eq!(stats.input_tokens, Some(10));
        assert_eq!(stats.model_calls, None);
        let (r, stats) = measure(|| {
            Wire::new(input(&[]), Vec::new())
                .metered(provider_usage::capture())
                .codex_turn(peer, "lost acknowledgement", false)
        });
        assert!(r.is_err());
        assert_eq!(
            stats,
            Usage {
                submitted: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn usage_reads_only_the_matching_agy_terminal_result() {
        let peer = Peer::new(Host::AgyCli, ID).unwrap();
        let mut stream = vec![
            json!({"event":"init","conversation_id":ID}),
            json!({"event":"step_update","step_update":{"conversation_id":ID,"state":"DONE","usage":{"input_tokens":999}}}),
            json!({"event":"result","result":{"conversation_id":ID,"status":"SUCCESS","num_turns":1,
                "usage":{"input_tokens":10418,"output_tokens":589,"cache_read_tokens":8113,"thinking_tokens":551,"total_tokens":11007},
                "response":"ok"}}),
        ];
        let run = |frames: &[Value]| {
            measure(|| {
                Wire::new(input(frames), Vec::new())
                    .metered(provider_usage::capture())
                    .agy(&cwd(), Some(peer), "private")
            })
        };
        let (result, counts) = run(&stream);
        assert_eq!(result.unwrap().1, "ok");
        assert_eq!(
            counts,
            Usage {
                submitted: true,
                model_calls: None,
                input_tokens: Some(10418),
                output_tokens: Some(589),
                cached_tokens: Some(8113),
                reasoning_tokens: Some(551)
            }
        );
        stream[2]["result"]["status"] = json!("ERROR");
        let (failed, observed) = run(&stream);
        assert!(failed.is_err());
        assert_eq!(observed, counts);
        stream[2]["result"]["conversation_id"] = json!(OTHER);
        let (failed, observed) = run(&stream);
        assert!(failed.is_err());
        assert_eq!(
            observed,
            Usage {
                submitted: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn usage_agy_resumed_turn_keeps_large_cache_and_excludes_cumulative_totals() {
        let peer = Peer::new(Host::AgyCli, ID).unwrap();
        let step = |id: &str, index: u64, kind: &str, usage: Value| {
            json!({"event":"step_update","step_update":{"conversation_id":id,"step_index":index,"state":"DONE",
                "step_type":kind,"usage":usage}})
        };
        let prior = json!({"input_tokens":30384,"output_tokens":4,"cache_read_tokens":0,"thinking_tokens":0,"total_tokens":30388});
        let usage = json!({"input_tokens":278,"output_tokens":4,"cache_read_tokens":30214,"thinking_tokens":0,"total_tokens":282});
        let current = step(ID, 4, "agent_response", usage);
        let mut active = current.clone();
        active["step_update"]["state"] = json!("ACTIVE");
        let result = json!({"event":"result","result":{"conversation_id":ID,"status":"SUCCESS","num_turns":2,"response":"ok",
            "usage":{"input_tokens":30662,"output_tokens":8,"thinking_tokens":0,"cache_read_tokens":30214,"total_tokens":30670}}});
        let mut frames = vec![
            json!({"event":"init","conversation_id":ID}),
            step(ID, 0, "user_input", Value::Null),
            step(ID, 2, "agent_response", prior.clone()),
            step(ID, 3, "user_input", Value::Null),
            step(ID, 2, "agent_response", prior.clone()),
            step(OTHER, 5, "checkpoint", prior),
            active,
            current.clone(),
            current.clone(),
            step(ID, 3, "user_input", Value::Null),
            step(ID, 6, "tool", Value::Null),
            result.clone(),
        ];
        let run = |frames: &[Value]| {
            let mut out = Vec::new();
            let (answer, usage) = measure(|| {
                Wire::new(input(frames), &mut out)
                    .metered(provider_usage::capture())
                    .agy(&cwd(), Some(peer), "private fixture")
            });
            assert_eq!(answer.unwrap().1, "ok");
            assert_eq!(sent(&out).len(), 1);
            usage
        };
        let expected = Usage {
            submitted: true,
            model_calls: None,
            input_tokens: Some(278),
            output_tokens: Some(4),
            cached_tokens: Some(30214),
            reasoning_tokens: Some(0),
        };
        assert_eq!(run(&frames), expected);
        let unknown = Usage {
            submitted: true,
            ..Default::default()
        };
        assert_eq!(run(&[current.clone(), result.clone()]), unknown);
        frames.last_mut().unwrap()["result"]
            .as_object_mut()
            .unwrap()
            .remove("num_turns");
        assert_eq!(run(&frames), expected);
        assert_eq!(run(&[frames.last().unwrap().clone()]), unknown);
        let mut conflict = current;
        conflict["step_update"]["usage"]["cache_read_tokens"] = json!(999);
        frames.insert(frames.len() - 1, conflict);
        assert_eq!(run(&frames), unknown);
    }

    #[test]
    fn usage_agy_counts_distinct_checkpoint_once_with_or_without_init() {
        let mut stream = vec![
            json!({"event":"step_update","step_update":{"conversation_id":ID,"step_index":11,"state":"DONE","step_type":"user_input"}}),
            json!({"event":"step_update","step_update":{"conversation_id":ID,"step_index":12,"state":"DONE","step_type":"agent_response",
                "usage":{"input_tokens":42,"output_tokens":6,"cache_read_tokens":100,"thinking_tokens":2}}}),
            json!({"event":"step_update","step_update":{"conversation_id":ID,"step_index":13,"state":"DONE","step_type":"checkpoint",
                "usage":{"input_tokens":5,"output_tokens":1,"cache_read_tokens":20,"thinking_tokens":0}}}),
            json!({"event":"result","result":{"conversation_id":ID,"status":"SUCCESS","num_turns":4,"response":"ok",
                "usage":{"input_tokens":201,"output_tokens":55,"cache_read_tokens":360,"thinking_tokens":10}}}),
        ];
        stream.insert(3, stream[2].clone());
        let run = |frames: &[Value]| {
            let (answer, usage) = measure(|| {
                Wire::new(input(frames), Vec::new())
                    .metered(provider_usage::capture())
                    .agy(&cwd(), None, "fixture")
            });
            assert!(answer.is_ok());
            usage
        };
        let expected = Usage {
            submitted: true,
            model_calls: None,
            input_tokens: Some(47),
            output_tokens: Some(7),
            cached_tokens: Some(120),
            reasoning_tokens: Some(2),
        };
        assert_eq!(run(&stream), expected);
        stream.insert(0, json!({"event":"init","conversation_id":ID}));
        assert_eq!(run(&stream), expected);
        stream[1]["step_update"]["conversation_id"] = json!(OTHER);
        assert_eq!(
            run(&stream),
            Usage {
                submitted: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn usage_timeout_keeps_observed_counts_and_isolates_late_worker_events() {
        let ((release, worker), stats) = measure(|| {
            let mut collector = provider_usage::capture().unwrap();
            let (noted, ready) = mpsc::sync_channel(1);
            let (release, wait) = mpsc::sync_channel(1);
            let worker = thread::spawn(move || {
                collector.target(Peer::new(Host::Codex, ID).unwrap());
                collector.submitted();
                collector.turn("t");
                collector.observe(&usage_sample(ID, "t", 0, 1));
                noted.send(()).unwrap();
                wait.recv().unwrap();
                collector.observe(&usage_sample(ID, "t", 1, 3));
            });
            ready.recv_timeout(Duration::from_secs(3)).unwrap();
            let (_pending, rx) = mpsc::sync_channel(1);
            assert!(collect(rx, Instant::now(), |_| panic!("unexpected ID")).is_err());
            (release, worker)
        });
        let (_, other) = measure(|| {
            release.send(()).unwrap();
            worker.join().unwrap();
        });
        assert!(stats.submitted);
        assert_eq!(stats.input_tokens, Some(10));
        assert_eq!(stats.output_tokens, Some(4));
        assert_eq!(other, Usage::default());
    }

    #[test]
    fn usage_worker_uses_only_explicit_context_and_keeps_nested_scopes_separate() {
        let (inner, outer) = measure(|| {
            let worker = provider_usage::capture();
            let (_, nested) = measure(|| {
                thread::spawn(move || {
                    assert!(provider_usage::capture().is_none());
                    let mut wire = Wire::new(input(&[]), Vec::new()).metered(worker);
                    assert!(wire.agy(&cwd(), None, "fixture").is_err());
                })
                .join()
                .unwrap();
            });
            nested
        });
        assert_eq!(inner, Usage::default());
        assert_eq!(
            outer,
            Usage {
                submitted: true,
                ..Default::default()
            }
        );
        assert!(provider_usage::capture().is_none());
    }

    fn project_fixture() -> Value {
        json!({"id":"project-a","name":desktop_project::name(&cwd()).unwrap(),"roots":[{"path":host_dir(&cwd()).unwrap()}]})
    }
    #[test]
    fn find_only_never_creates_even_when_absent() {
        // Name validation must precede any app-server process or model work.
        assert!(
            ensure_codex_project(&cwd(), " invalid ", Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("名称")
        );
        let name = desktop_project::name(&cwd()).unwrap();
        for (entries, expected) in [
            (json!([]), None),
            (json!([project_fixture()]), Some("project-a")),
        ] {
            let frames = [
                json!({"id":1,"result":{}}),
                json!({"id":100,"result":{"data":entries,"nextCursor":null}}),
            ];
            let mut out = Vec::new();
            let result = Wire::new(input(&frames), &mut out)
                .find_project(&cwd(), &name)
                .unwrap();
            assert_eq!(result.as_deref(), expected);
            assert_eq!(
                sent(&out)
                    .iter()
                    .map(|v| v["method"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["initialize", "initialized", "project/list"]
            );
        }
    }
    #[test]
    fn project_reuse_waits_for_every_page_and_rejects_late_conflicts() {
        let name = desktop_project::name(&cwd()).unwrap();
        let mut frames = vec![
            json!({"id":1,"result":{}}),
            json!({"id":100,"result":{"data":[],"nextCursor":"second"}}),
            json!({"id":101,"result":{"data":[project_fixture()],"nextCursor":null}}),
        ];
        let mut out = Vec::new();
        assert_eq!(
            Wire::new(input(&frames), &mut out)
                .ensure_project(&cwd(), &name)
                .unwrap(),
            "project-a"
        );
        let calls = sent(&out);
        assert_eq!(calls[3]["params"]["cursor"], "second");
        assert!(!calls.iter().any(|c| c["method"] == "project/create"));
        frames[2]["result"]["nextCursor"] = json!("third");
        let mut conflict = project_fixture();
        conflict["id"] = json!("project-b");
        conflict["name"] = json!("another name");
        frames.push(json!({"id":102,"result":{"data":[conflict],"nextCursor":null}}));
        out.clear();
        assert!(
            Wire::new(input(&frames), &mut out)
                .ensure_project(&cwd(), &name)
                .is_err()
        );
        assert_eq!(sent(&out).last().unwrap()["method"], "project/list");
    }
    #[test]
    fn invalid_pagination_never_becomes_create() {
        for page in [
            json!({"data":[],"nextCursor":"loop"}),
            json!({"data":[]}),
            json!({"nextCursor":null,"data":[{"projectId":"guess","name":"x","roots":[]}]}),
            json!({"nextCursor":null,"data":[{"id":"project-a","name":"x","roots":[{"uri":"wrong-key"}]}]}),
        ] {
            let frames = [
                json!({"id":1,"result":{}}),
                json!({"id":100,"result":{"data":[],"nextCursor":"loop"}}),
                json!({"id":101,"result":page}),
            ];
            let mut out = Vec::new();
            assert!(
                Wire::new(input(&frames), &mut out)
                    .ensure_project(&cwd(), "project")
                    .is_err()
            );
            assert!(!sent(&out).iter().any(|c| c["method"] == "project/create"));
        }
    }
    #[test]
    fn project_creation_is_stable_and_checks_returned_root_name_and_id() {
        let name = desktop_project::name(&cwd()).unwrap();
        let path = host_dir(&cwd()).unwrap();
        let mut frames = [
            json!({"id":1,"result":{}}),
            json!({"id":100,"result":{"data":[],"nextCursor":null}}),
            json!({"id":700,"result":{"project":project_fixture()}}),
        ];
        let mut out = Vec::new();
        assert_eq!(
            Wire::new(input(&frames), &mut out)
                .ensure_project(&cwd(), &name)
                .unwrap(),
            "project-a"
        );
        let calls = sent(&out);
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3]["method"], "project/create");
        assert_eq!(
            calls[3]["params"],
            json!({"name":name,"roots":[{"path":path}],"idempotencyKey":project_key(&path,&name)})
        );
        assert_ne!(
            project_key(&path, &name),
            project_key(&path, "other-project-name")
        );
        assert_ne!(
            project_key(&path, &name),
            project_key(&(path.clone() + "/other"), &name)
        );
        for (field, invalid) in [
            ("name", json!("mismatched")),
            ("id", json!("")),
            ("roots", json!([])),
        ] {
            frames[2]["result"]["project"] = project_fixture();
            frames[2]["result"]["project"][field] = invalid;
            out.clear();
            assert!(
                Wire::new(input(&frames), &mut out)
                    .ensure_project(&cwd(), &name)
                    .is_err()
            );
            assert_eq!(
                sent(&out)[3]["params"]["idempotencyKey"],
                calls[3]["params"]["idempotencyKey"]
            );
        }
    }
    fn project_link_frames() -> Vec<Value> {
        let mut t = sample_thread();
        t["threadSource"] = json!(DESKTOP_SOURCE);
        t["projectId"] = Value::Null;
        let mut assigned = t.clone();
        assigned["projectId"] = json!("project-a");
        vec![
            json!({"id":1,"result":{}}),
            json!({"id":100,"result":{"data":[project_fixture()],"nextCursor":null}}),
            json!({"id":3,"result":{"project":project_fixture()}}),
            json!({"id":13,"result":{"data":[t],"nextCursor":null}}),
            json!({"id":2,"result":{"thread":t}}),
            json!({"id":11,"result":{"thread":assigned}}),
            json!({"id":12,"result":{"thread":assigned}}),
        ]
    }

    fn assert_membership_read_only(frames: &[Value], allow_link: bool, ok: bool) -> Vec<Value> {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut out = Vec::new();
        let result =
            Wire::new(input(frames), &mut out).membership(&cwd(), peer, "project-a", allow_link);
        assert_eq!(result.is_ok(), ok, "{result:?}");
        let calls = sent(&out);
        for call in &calls {
            assert!(matches!(
                call["method"].as_str(),
                Some(
                    "initialize"
                        | "initialized"
                        | "project/list"
                        | "project/read"
                        | "thread/list"
                        | "thread/read"
                )
            ));
            if call["method"] == "thread/read" {
                assert_eq!(call["params"], json!({"threadId":ID,"includeTurns":false}));
            }
        }
        calls
    }

    fn multi_root_frames() -> Vec<Value> {
        let mut frames = project_link_frames();
        let roots = json!([
            {"path":host_dir(&cwd()).unwrap()},
            {"path":host_dir(&cwd().join("extra-a")).unwrap()},
            {"path":host_dir(&cwd().join("extra-b")).unwrap()}
        ]);
        frames[1]["result"]["data"][0]["roots"] = roots.clone();
        frames[2]["result"]["project"]["roots"] = roots;
        frames[3]["result"]["data"][0]["threadSource"] = Value::Null;
        frames[3]["result"]["data"][0]["projectId"] = json!("project-a");
        frames[4]["result"]["thread"]["projectId"] = json!("project-a");
        frames
    }

    #[test]
    fn extra_roots_are_reported_in_order_only_for_existing_membership() {
        let mut frames = multi_root_frames();
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut out = Vec::new();
        let found = Wire::new(input(&frames), &mut out)
            .membership(&cwd(), peer, "project-a", false)
            .unwrap();
        assert_eq!(found, project_row(&frames[2]["result"]["project"]).unwrap());
        assert_eq!(found.roots.len(), 3);
        assert_membership_read_only(&frames, false, true);
        assert_membership_read_only(&frames, true, false);

        // Even if a repair would normally be available, a multi-root project
        // must not trigger a metadata update, create or managed operation.
        frames[3]["result"]["data"][0]["projectId"] = Value::Null;
        frames[4]["result"]["thread"]["projectId"] = Value::Null;
        assert_membership_read_only(&frames, false, false);
        assert_membership_read_only(&frames, true, false);
        let name = desktop_project::name(&cwd()).unwrap();
        for ensure_project in [false, true] {
            out.clear();
            let mut wire = Wire::new(input(&frames), &mut out);
            if ensure_project {
                assert!(wire.ensure_project(&cwd(), &name).is_err())
            } else {
                assert!(wire.find_project(&cwd(), &name).is_err())
            }
            drop(wire);
            assert_eq!(sent(&out).last().unwrap()["method"], "project/list");
        }
    }

    #[test]
    fn multi_root_read_does_not_relax_thread_or_project_identity() {
        for (a, b) in [(0, 1), (1, 2)] {
            let mut frames = multi_root_frames();
            frames[2]["result"]["project"]["roots"]
                .as_array_mut()
                .unwrap()
                .swap(a, b);
            assert_membership_read_only(&frames, false, false);
        }
        for (key, bad) in [
            (
                "/2/result/project/roots/2/path",
                json!(host_dir(&cwd().join("changed")).unwrap()),
            ),
            ("/2/result/project/id", json!("project-b")),
            ("/2/result/project/name", json!("wrong-name")),
            ("/3/result/data/0/id", json!(OTHER)),
            ("/3/result/data/0/projectId", json!("project-b")),
            ("/3/result/data/0/threadSource", json!(TEAM_SOURCE)),
            ("/4/result/thread/threadSource", Value::Null),
            ("/4/result/thread/threadSource", json!(TEAM_SOURCE)),
            (
                "/4/result/thread/cwd",
                json!(host_dir(&cwd().join("extra-a")).unwrap()),
            ),
            ("/4/result/thread/id", json!(OTHER)),
            ("/4/result/thread/projectId", json!("project-b")),
        ] {
            let mut frames = Value::Array(multi_root_frames());
            *frames.pointer_mut(key).unwrap() = bad;
            assert_membership_read_only(frames.as_array().unwrap(), false, false);
        }
    }

    #[test]
    fn existing_membership_requires_one_exact_unarchived_index_row_and_no_history() {
        let mut frames = project_link_frames();
        frames[3]["result"]["data"][0]["projectId"] = json!("project-a");
        frames[4]["result"]["thread"]["projectId"] = json!("project-a");
        let calls = assert_membership_read_only(&frames, false, true);
        let q = &calls[4]["params"];
        assert_eq!(q["includedThreadIds"], json!([ID]));
        assert_eq!(q["archived"], false);
        assert_eq!(q["useStateDbOnly"], true);
        assert_eq!(q["limit"], 1);
        assert!(
            q["sourceKinds"]
                .as_array()
                .unwrap()
                .contains(&json!("appServer"))
        );
        assert_membership_read_only(&project_link_frames(), false, false);
        for allow_link in [false, true] {
            let base = if allow_link {
                project_link_frames()
            } else {
                frames.clone()
            };
            for (key, bad) in [
                ("/3/result/data", json!([])),
                (
                    "/3/result/data",
                    json!([base[3]["result"]["data"][0], base[3]["result"]["data"][0]]),
                ),
                ("/3/result/nextCursor", json!("more")),
                ("/3/result/data/0/id", json!(OTHER)),
                ("/3/result/data/0/threadSource", json!(TEAM_SOURCE)),
                ("/3/result/data/0/cwd", json!("other")),
                ("/3/result/data/0/projectId", json!("project-b")),
            ] {
                let mut trial = Value::Array(base.clone());
                *trial.pointer_mut(key).unwrap() = bad;
                assert_membership_read_only(trial.as_array().unwrap(), allow_link, false);
            }
            for idx in [3, 4] {
                let mut trial = base.clone();
                if idx == 3 {
                    trial[3]["result"]["data"][0]["archived"] = json!(true)
                } else {
                    trial[4]["result"]["thread"]["archivedAt"] = json!(1)
                }
                assert_membership_read_only(&trial, allow_link, false);
            }
        }
    }

    #[test]
    fn null_source_allowed_only_for_an_explicit_index_placeholder() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = project_link_frames();
        frames[3]["result"]["data"][0]["threadSource"] = Value::Null;
        let mut out = Vec::new();
        Wire::new(input(&frames), &mut out)
            .link_project(&cwd(), peer, "project-a")
            .unwrap();
        for i in [5, 6] {
            let mut invalid = frames.clone();
            invalid[i]["result"]["thread"]["threadSource"] = Value::Null;
            out.clear();
            assert!(
                Wire::new(input(&invalid), &mut out)
                    .link_project(&cwd(), peer, "project-a")
                    .is_err()
            );
            assert_eq!(
                sent(&out)
                    .iter()
                    .filter(|v| v["method"] == "thread/metadata/update")
                    .count(),
                1
            );
        }
        frames[3]["result"]["data"][0]["projectId"] = json!("project-a");
        frames[4]["result"]["thread"]["projectId"] = json!("project-a");
        assert_membership_read_only(&frames, false, true);
        for allow_link in [false, true] {
            let mut missing = frames.clone();
            missing[3]["result"]["data"][0]
                .as_object_mut()
                .unwrap()
                .remove("threadSource");
            assert_membership_read_only(&missing, allow_link, false);
            for source in [Value::Null, json!(TEAM_SOURCE)] {
                let mut changed = frames.clone();
                changed[4]["result"]["thread"]["threadSource"] = source;
                assert_membership_read_only(&changed, allow_link, false);
            }
        }
    }
    #[test]
    fn membership_checks_and_links_reject_conflicts_on_later_pages_without_writing() {
        for allow_link in [false, true] {
            let mut frames = project_link_frames();
            if !allow_link {
                frames[3]["result"]["data"][0]["projectId"] = json!("project-a");
                frames[4]["result"]["thread"]["projectId"] = json!("project-a");
            }
            let mut missing = frames.clone();
            missing[1]["result"]["data"] = json!([]);
            assert_membership_read_only(&missing, allow_link, false);
            let mut different_id = frames.clone();
            different_id[1]["result"]["data"][0]["id"] = json!("project-b");
            assert_membership_read_only(&different_id, allow_link, false);
            frames[1]["result"]["nextCursor"] = json!("page-2");
            frames.insert(2, json!({"id":101,"result":{"data":[],"nextCursor":null}}));
            let mut conflict = project_fixture();
            conflict["id"] = json!("project-b");
            for (key, value) in [
                ("name", conflict["name"].clone()),
                ("name", json!("renamed")),
                (
                    "roots",
                    json!([{"path":host_dir(&cwd().join("other")).unwrap()}]),
                ),
                ("id", json!("project-a")),
            ] {
                let mut second = conflict.clone();
                second[key] = value;
                frames[2]["result"]["data"] = json!([second]);
                let calls = assert_membership_read_only(&frames, allow_link, false);
                assert_eq!(calls.last().unwrap()["method"], "project/list");
                assert_eq!(calls.last().unwrap()["params"]["cursor"], "page-2");
            }
        }
    }
    #[test]
    fn linking_is_metadata_only_and_requires_verified_readback() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = project_link_frames();
        let mut out = Vec::new();
        Wire::new(input(&frames), &mut out)
            .link_project(&cwd(), peer, "project-a")
            .unwrap();
        let calls = sent(&out);
        assert_eq!(
            calls
                .iter()
                .map(|v| v["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "initialized",
                "project/list",
                "project/read",
                "thread/list",
                "thread/read",
                "thread/metadata/update",
                "thread/read"
            ]
        );
        assert_eq!(
            calls[6]["params"],
            json!({"threadId":ID,"projectId":"project-a"})
        );
        assert_eq!(calls[5]["params"], calls[7]["params"]);
        assert_eq!(calls[7]["params"]["includeTurns"], false);
        frames[3]["result"]["data"][0]["projectId"] = json!("project-a");
        frames[4]["result"]["thread"]["projectId"] = json!("project-a");
        out.clear();
        Wire::new(input(&frames), &mut out)
            .link_project(&cwd(), peer, "project-a")
            .unwrap();
        assert_eq!(sent(&out).len(), 6);
        for index in [5, 6] {
            frames = project_link_frames();
            frames[index]["result"]["thread"]["projectId"] = json!("changed-under-us");
            out.clear();
            assert!(
                Wire::new(input(&frames), &mut out)
                    .link_project(&cwd(), peer, "project-a")
                    .is_err()
            );
            assert_eq!(
                sent(&out)
                    .iter()
                    .filter(|m| m["method"] == "thread/metadata/update")
                    .count(),
                1
            );
        }
    }
    #[test]
    fn never_reassign_existing_or_unidentified_chats() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        for (key, value) in [
            ("/2/result/project/name", json!("wrong name")),
            ("/2/result/project/id", json!("wrong-project")),
            ("/2/result/project/roots", json!([])),
            ("/4/result/thread/projectId", json!("another-project")),
            ("/4/result/thread/projectId", json!("")),
            ("/4/result/thread/threadSource", json!(TEAM_SOURCE)),
            ("/4/result/thread/cwd", json!("relative")),
            ("/4/result/thread/ephemeral", json!(true)),
            ("/4/result/thread/id", json!(OTHER)),
        ] {
            let mut frames = Value::Array(project_link_frames());
            *frames.pointer_mut(key).unwrap() = value;
            let mut out = Vec::new();
            assert!(
                Wire::new(input(frames.as_array().unwrap()), &mut out)
                    .link_project(&cwd(), peer, "project-a")
                    .is_err()
            );
            assert!(
                !sent(&out)
                    .iter()
                    .any(|m| m["method"] == "thread/metadata/update")
            );
        }
        let mut frames = project_link_frames();
        frames[4]["result"]["thread"]
            .as_object_mut()
            .unwrap()
            .remove("projectId");
        let mut out = Vec::new();
        assert!(
            Wire::new(input(&frames), &mut out)
                .link_project(&cwd(), peer, "project-a")
                .is_err()
        );
        assert!(
            !sent(&out)
                .iter()
                .any(|m| m["method"] == "thread/metadata/update")
        );
    }
    #[test]
    fn failed_assignment_saves_fresh_thread_id_without_starting_a_turn() {
        let mut t = sample_thread();
        t["projectId"] = json!("wrong-project");
        t["threadSource"] = json!(DESKTOP_SOURCE);
        let frames = [
            json!({"id":1,"result":{}}),
            json!({"id":4,"result":{"thread":t}}),
        ];
        let (tx, rx) = mpsc::channel();
        let mut out = Vec::new();
        assert!(
            Wire::new(input(&frames), &mut out)
                .tracked(move |p| {
                    tx.send(p).unwrap();
                    Ok(())
                })
                .desktop_codex(&cwd(), "project-a", "name", "greeting")
                .is_err()
        );
        assert_eq!(rx.try_recv().unwrap().id.to_string(), ID);
        assert_eq!(sent(&out).last().unwrap()["method"], "thread/start");
    }
    #[test]
    fn desktop_verification_reads_exactly_one_thread_and_never_takes_ownership() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut thread = sample_thread();
        thread["threadSource"] = json!(DESKTOP_SOURCE);
        for altered in [
            None,
            Some(("id", json!(OTHER))),
            Some(("cwd", json!("relative"))),
            Some(("threadSource", json!(TEAM_SOURCE))),
            Some(("threadSource", Value::Null)),
            Some(("ephemeral", json!(true))),
            Some(("ephemeral", Value::Null)),
            Some(("parentThreadId", json!(OTHER))),
        ] {
            let valid = altered.is_none();
            let mut t = thread.clone();
            if let Some((key, value)) = altered {
                t[key] = value
            }
            let frames = [
                json!({"id":1,"result":{}}),
                json!({"id":2,"result":{"thread":t}}),
            ];
            let mut out = Vec::new();
            let mut wire = Wire::new(input(&frames), &mut out)
                .tracked(|_| panic!("verification cannot adopt sessions"));
            assert_eq!(wire.verify_desktop(&cwd(), peer).is_ok(), valid);
            assert!(wire.completed_role.is_none());
            drop(wire);
            let msgs = sent(&out);
            assert_eq!(
                msgs.iter()
                    .map(|q| q["method"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["initialize", "initialized", "thread/read"]
            );
            assert_eq!(
                msgs[2]["params"],
                json!({"threadId":ID,"includeTurns":false})
            );
        }
        assert!(verify_desktop_codex(&cwd(), peer, Duration::ZERO).is_err());
        assert!(
            verify_desktop_codex(
                &cwd(),
                Peer::new(Host::Agy, ID).unwrap(),
                Duration::from_secs(1)
            )
            .is_err()
        );
    }

    #[test]
    fn desktop_codex_starts_persistent_chat_preserving_policy_and_never_parks() {
        let mut frames = vec![json!({"id":1,"result":{}})];
        frames.extend(result_frames());
        frames[1]["result"] = json!({"thread":sample_thread(),"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"on-request"});
        frames[1]["result"]["thread"]["threadSource"] = json!(DESKTOP_SOURCE);
        frames[1]["result"]["thread"]["projectId"] = json!("project-a");
        frames.push(json!({"id":10,"result":{}}));
        let mut out = Vec::new();
        let (tx, rx) = mpsc::channel();
        let mut wire = Wire::new(input(&frames), &mut out).tracked(move |id| {
            tx.send(id).unwrap();
            Ok(())
        });
        let (peer, msg) = wire
            .desktop_codex(
                &cwd(),
                "project-a",
                "HIAI 独立会话",
                "No tools, reply hello.",
            )
            .unwrap();
        assert_eq!(msg, "完整答复");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![peer]);
        assert!(wire.completed_role.is_none());
        drop(wire);
        let msgs = sent(&out);
        assert_eq!(
            msgs.iter()
                .map(|v| v["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "initialize",
                "initialized",
                "thread/start",
                "turn/start",
                "thread/name/set"
            ]
        );
        assert_eq!(
            msgs[2]["params"],
            json!({"cwd":host_dir(&cwd()).unwrap(),"ephemeral":false,"threadSource":"hiai.desktop","projectId":"project-a"})
        );
        assert_eq!(msgs[3]["params"]["threadId"], ID);
        assert_eq!(
            msgs[3]["params"]["input"][0]["text"],
            "No tools, reply hello."
        );
        assert_eq!(
            msgs[4]["params"],
            json!({"threadId":ID,"name":"HIAI 独立会话"})
        );
        assert!(!String::from_utf8(out).unwrap().contains(TEXT_ONLY));
    }
    #[test]
    fn desktop_codex_refuses_wrong_project_or_attached_thread_before_greeting() {
        let mut t = sample_thread();
        for (key, value) in [
            ("threadSource", json!(TEAM_SOURCE)),
            ("cwd", json!("wrong")),
            ("parentThreadId", json!(ID)),
            ("forkedFromId", json!(ID)),
            ("ephemeral", json!(true)),
        ] {
            let mut out = Vec::new();
            t[key] = value;
            let frames = [
                json!({"id":1,"result":{}}),
                json!({"id":4,"result":{"thread":t}}),
            ];
            let result = Wire::new(input(&frames), &mut out)
                .tracked(|_| panic!("wrong conversation"))
                .desktop_codex(&cwd(), "project-a", "name", "hello");
            assert!(result.is_err());
            assert!(!sent(&out).iter().any(|v| v["method"] == "turn/start"));
            t = sample_thread();
        }
    }
    #[test]
    fn desktop_codex_id_is_delivered_even_when_title_fails() {
        let mut frames = vec![json!({"id":1,"result":{}})];
        frames.extend(result_frames());
        frames[1]["result"]["thread"]["projectId"] = json!("project-a");
        frames.push(json!({"id":10,"error":{"message":"private failure"}}));
        let (tx, rx) = mpsc::channel();
        let mut out = Vec::new();
        let result = Wire::new(input(&frames), &mut out)
            .tracked(move |peer| {
                tx.send(peer).unwrap();
                Ok(())
            })
            .desktop_codex(&cwd(), "project-a", "test", "hello");
        assert!(!format!("{:#}", result.unwrap_err()).contains("private"));
        assert_eq!(rx.try_recv().unwrap().id.to_string(), ID);
        assert_eq!(
            sent(&out)
                .iter()
                .filter(|item| item["method"] == "thread/start")
                .count(),
            1
        );
        assert!(
            new_desktop_codex(&cwd(), "project-a", "", "hello", Duration::ZERO, |_| Ok(()))
                .is_err()
        );
    }

    #[test]
    fn codex_new_thread_is_persistent_denies_callbacks_and_waits_for_own_final_event() {
        let mut frames = vec![
            json!({"id":1,"result":{}}),
            json!({"id":5,"method":"item/commandExecution/requestApproval","params":{"command":"blocked"}}),
        ];
        frames.extend(result_frames());
        let mut out = Vec::new();
        let prompt = "input\n{\"method\":\"turn/start\"}";
        let result = Wire::new(input(&frames), &mut out)
            .codex(&cwd(), None, prompt)
            .unwrap();
        assert_eq!(result.0.id.to_string(), ID);
        assert_eq!(result.1, "完整答复");
        let msgs = sent(&out);
        assert_eq!(msgs[0]["params"]["clientInfo"]["name"], "hiai");
        assert_eq!(msgs[2]["method"], "thread/start");
        assert_eq!(msgs[2]["params"]["threadSource"], TEAM_SOURCE);
        assert_eq!(msgs[2]["params"]["sandbox"], "read-only");
        assert_eq!(msgs[2]["params"]["approvalPolicy"], "never");
        assert_eq!(msgs[2]["params"]["ephemeral"], false);
        assert_eq!(msgs[3]["error"]["code"], -32601);
        assert_eq!(msgs[4]["params"]["input"][0]["text"], prompt);
        assert_eq!(msgs.len(), 5);
    }
    #[test]
    fn codex_resume_checks_history_and_rejects_active_or_switched_threads() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = vec![
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"thread":sample_thread()}}),
            json!({"id":3,"result":{"data":[{"status":"completed"}]}}),
        ];
        frames.extend(result_frames());
        let mut out = Vec::new();
        Wire::new(input(&frames), &mut out)
            .codex(&cwd(), Some(peer), "resume")
            .unwrap();
        assert_eq!(sent(&out)[4]["method"], "thread/resume");
        assert_eq!(sent(&out)[4]["params"]["threadId"], ID);
        for (key, val) in [
            ("/1/result/thread/status/type", json!("active")),
            ("/1/result/thread/cwd", json!("wrong-project")),
            ("/2/result/data/0/status", json!("inProgress")),
            ("/3/result/thread/id", json!(OTHER)),
            ("/3/result/thread/ephemeral", json!(true)),
            ("/3/result/sandbox/type", json!("workspaceWrite")),
        ] {
            let mut trial = Value::Array(frames.clone());
            *trial.pointer_mut(key).unwrap() = val;
            out.clear();
            assert!(
                Wire::new(input(trial.as_array().unwrap()), &mut out)
                    .codex(&cwd(), Some(peer), "never sent")
                    .is_err()
            );
            assert!(!sent(&out).iter().any(|q| q["method"] == "turn/start"));
        }
    }
    fn dedicated_thread() -> Value {
        let mut thread = sample_thread();
        thread["threadSource"] = json!(TEAM_SOURCE);
        thread["originator"] = json!("hiai");
        thread
    }

    #[test]
    fn dedicated_codex_role_restores_only_its_own_id_and_parks_after_completion() {
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = vec![
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"thread":dedicated_thread()}}),
            json!({"id":3,"result":{"data":[{"status":"completed"}]}}),
            json!({"id":6,"result":{"data":[{"id":ID}]}}),
            json!({"id":7,"result":{"thread":dedicated_thread()}}),
        ];
        let mut turn = result_frames();
        turn[0]["result"]["thread"] = dedicated_thread();
        frames.extend(turn);
        frames.push(json!({"id":8,"result":{"data":[]}}));
        frames.push(json!({"id":9,"result":{}}));
        let mut out = Vec::new();
        let mut io = Wire::new(input(&frames), &mut out);
        let (actual, answer) = io.codex(&cwd(), Some(peer), "question").unwrap();
        io.park_completed_role().unwrap();
        drop(io);
        assert_eq!((actual, answer.as_str()), (peer, "完整答复"));
        let calls = sent(&out);
        assert_eq!(calls[0]["params"]["capabilities"]["experimentalApi"], true);
        assert_eq!(calls[8]["params"]["ancestorThreadId"], ID);
        assert_eq!(calls[4]["method"], "thread/list");
        assert_eq!(
            calls[4]["params"],
            json!({"includedThreadIds":[ID],"archived":true,"limit":1})
        );
        for (index, method) in [
            (5, "thread/unarchive"),
            (6, "thread/resume"),
            (7, "turn/start"),
            (9, "thread/archive"),
        ] {
            assert_eq!(calls[index]["method"], method);
            assert_eq!(calls[index]["params"]["threadId"], ID);
        }
        for (key, val, can_restore) in [
            ("/2/result/data/0/status", json!("inProgress"), false),
            ("/3/result/data/0/id", json!(OTHER), false),
            ("/4/result/thread/id", json!(OTHER), true),
            ("/4/result/thread/originator", json!("not-hiai"), true),
            ("/5/result/thread/threadSource", json!("user"), true),
        ] {
            let mut trial = Value::Array(frames.clone());
            *trial.pointer_mut(key).unwrap() = val;
            out.clear();
            assert!(
                Wire::new(input(trial.as_array().unwrap()), &mut out)
                    .codex(&cwd(), Some(peer), "never sent")
                    .is_err()
            );
            let calls = sent(&out);
            assert_eq!(
                calls.iter().any(|v| v["method"] == "thread/unarchive"),
                can_restore
            );
            assert!(
                !calls
                    .iter()
                    .any(|v| matches!(v["method"].as_str(), Some("turn/start" | "thread/archive")))
            );
        }
    }

    #[test]
    fn archive_is_for_new_owned_roles_only_and_cannot_duplicate_a_reply() {
        for (key, val, park) in [
            ("threadSource", json!(TEAM_SOURCE), true),
            ("threadSource", json!("hiai"), false),
            ("originator", json!("Codex Desktop"), false),
            ("parentThreadId", json!(OTHER), false),
            ("attachedToThreadId", json!(OTHER), false),
            ("forkedFromId", json!(OTHER), false),
        ] {
            let mut frames = vec![json!({"id":1,"result":{}})];
            frames.extend(result_frames());
            let mut th = dedicated_thread();
            th[key] = val;
            frames[1]["result"]["thread"] = th;
            frames.push(json!({"id":8,"result":{"data":[]}}));
            frames.push(json!({"id":9,"error":{"message":"archive unavailable"}}));
            let mut out = Vec::new();
            let mut io = Wire::new(input(&frames), &mut out);
            let (_, answer) = io.codex(&cwd(), None, "hello").unwrap();
            assert_eq!(io.park_completed_role().is_err(), park);
            io.park_completed_role().unwrap();
            drop(io);
            assert_eq!(answer, "完整答复");
            let calls = sent(&out);
            assert_eq!(
                calls.iter().filter(|v| v["method"] == "turn/start").count(),
                1
            );
            assert_eq!(calls.iter().any(|v| v["method"] == "thread/archive"), park);
        }
    }

    #[test]
    fn archive_never_cascades_to_children_or_proceeds_on_unknown_state() {
        for children in [
            json!({"data":[{"id":OTHER}]}),
            json!({"data":[],"nextCursor":"more"}),
            json!({}),
        ] {
            let mut out = Vec::new();
            let mut io = Wire::new(input(&[json!({"id":8,"result":children})]), &mut out);
            io.completed_role = Some(Peer::new(Host::Codex, ID).unwrap());
            assert!(io.park_completed_role().is_err());
            drop(io);
            assert_eq!(sent(&out).len(), 1);
        }
    }

    #[test]
    fn codex_partial_or_failed_turn_is_not_a_response() {
        let mut frames = vec![json!({"id":1,"result":{}})];
        frames.extend(result_frames());
        let mut completion = frames.pop().unwrap();
        assert!(
            Wire::new(input(&frames), Vec::new())
                .codex(&cwd(), None, "q")
                .is_err()
        );
        completion["params"]["turn"]["status"] = json!("interrupted");
        frames.push(completion);
        assert!(
            Wire::new(input(&frames), Vec::new())
                .codex(&cwd(), None, "q")
                .is_err()
        );
    }
    #[test]
    fn codex_tracks_before_turn_and_stops_if_recording_fails() {
        let p = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = vec![json!({"id":1,"result":{}})];
        frames.extend(result_frames());
        let (send, recv) = mpsc::channel();
        // Only the initialize and thread/start responses arrived. The session
        // must survive an immediate EOF even though the first turn never did.
        let partial = Wire::new(input(&frames[..2]), Vec::new())
            .tracked(move |peer| {
                send.send(peer).unwrap();
                Ok(())
            })
            .codex(&cwd(), None, "welcome");
        assert!(partial.is_err());
        assert_eq!(recv.try_iter().collect::<Vec<_>>(), [p]);
        let mut out = Vec::new();
        let err = Wire::new(input(&frames), &mut out)
            .tracked(|_| bail!("write failed"))
            .codex(&cwd(), None, "must not be submitted")
            .unwrap_err();
        assert!(err.to_string().contains("登记"));
        assert!(!sent(&out).iter().any(|v| v["method"] == "turn/start"));
    }
    #[test]
    fn codex_tracks_only_the_confirmed_resumed_id() {
        let p = Peer::new(Host::Codex, ID).unwrap();
        let mut frames = vec![
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"thread":sample_thread()}}),
            json!({"id":3,"result":{"data":[]}}),
        ];
        frames.extend(result_frames());
        for switched in [false, true] {
            if switched {
                frames[3]["result"]["thread"]["id"] = json!(OTHER)
            }
            let (send, recv) = mpsc::channel();
            let result = Wire::new(input(&frames), Vec::new())
                .tracked(move |peer| {
                    send.send(peer).unwrap();
                    Ok(())
                })
                .codex(&cwd(), Some(p), "continue");
            assert_eq!(result.is_err(), switched);
            assert_eq!(recv.try_recv().ok(), (!switched).then_some(p));
        }
    }
    #[test]
    fn agy_tracks_init_or_result_once_even_on_failed_turn() {
        let p = Peer::new(Host::AgyCli, ID).unwrap();
        let init = json!({"event":"init","conversation_id":ID});
        let failed = json!({"event":"result","result":{"conversation_id":ID,"status":"ERROR"}});
        for frames in [
            vec![init.clone()],
            vec![failed.clone()],
            vec![init.clone(), init.clone(), failed],
        ] {
            let (send, recv) = mpsc::channel();
            let result = Wire::new(input(&frames), Vec::new())
                .tracked(move |peer| {
                    send.send(peer).unwrap();
                    Ok(())
                })
                .agy(&cwd(), None, "start");
            assert!(result.is_err());
            assert_eq!(recv.try_iter().collect::<Vec<_>>(), [p]);
        }
        let completed = json!({"event":"result","result":{"status":"SUCCESS","conversation_id":ID,"response":"ok"}});
        let mut out = Vec::new();
        let err = Wire::new(input(&[init, completed]), &mut out)
            .tracked(|_| bail!("save failed"))
            .agy(&cwd(), Some(p), "hello")
            .unwrap_err();
        assert!(err.to_string().contains("登记"));
        assert_eq!(sent(&out).len(), 1); // AGY emits init after its single input.
        let invalid = json!({"event":"init","conversation_id":OTHER});
        assert!(
            Wire::new(input(&[invalid]), Vec::new())
                .tracked(|_| panic!("unverified identity"))
                .agy(&cwd(), Some(p), "hello")
                .is_err()
        );
    }
    #[test]
    fn agy_uses_a_single_user_event_and_requires_success_with_matching_identity() {
        let p = Peer::new(Host::AgyCli, ID).unwrap();
        let mut frames = vec![
            json!({"event":"init","conversation_id":ID}),
            json!({"event":"step_update","step_update":{"text_delta":"unfinished"}}),
            json!({"event":"result","result":{"status":"SUCCESS","response":"delivered","conversation_id":ID}}),
        ];
        let mut out = Vec::new();
        let (sender, value) = Wire::new(input(&frames), &mut out)
            .agy(&cwd(), Some(p), "a\nb")
            .unwrap();
        assert_eq!(sender, p);
        assert_eq!(value, "delivered");
        assert_eq!(sent(&out).len(), 1);
        assert_eq!(sent(&out)[0]["event"], "user");
        assert!(
            sent(&out)[0]["message"]["content"]
                .as_str()
                .unwrap()
                .ends_with("a\nb")
        );
        frames[2]["result"]["conversation_id"] = json!(OTHER);
        assert!(
            Wire::new(input(&frames), Vec::new())
                .agy(&cwd(), None, "q")
                .is_err()
        );
        frames[2]["result"]["status"] = json!("ERROR");
        frames[2]["result"]["error"] = json!("PRIVATE_VALUE");
        let err = Wire::new(input(&frames), Vec::new())
            .agy(&cwd(), Some(p), "q")
            .unwrap_err();
        assert!(!format!("{err:#}").contains("PRIVATE_VALUE"));
    }
    #[test]
    fn codex_missing_sandbox_or_approval_never_sends_a_turn() {
        for field in ["sandbox", "approvalPolicy"] {
            let mut frames = vec![json!({"id":1,"result":{}})];
            frames.extend(result_frames());
            frames[1]["result"].as_object_mut().unwrap().remove(field);
            let mut out = Vec::new();
            assert!(
                Wire::new(input(&frames), &mut out)
                    .tracked(|_| panic!("unverified policy"))
                    .codex(&cwd(), None, "first")
                    .is_err()
            );
            assert!(!sent(&out).iter().any(|f| f["method"] == "turn/start"));
        }
    }

    #[test]
    fn agy_verifies_cwd_before_tracking_and_refuses_denied_actions() {
        let p = Peer::new(Host::AgyCli, ID).unwrap();
        let wrong = tempfile::tempdir().unwrap();
        let mut frames = vec![
            json!({"event":"init","conversation_id":ID,"init":{"cwd":wrong.path()}}),
            json!({"event":"result","result":{"conversation_id":ID,"status":"SUCCESS","response":"ok"}}),
        ];
        assert!(
            Wire::new(input(&frames), Vec::new())
                .tracked(|_| panic!("wrong workspace"))
                .agy(&cwd(), Some(p), "q")
                .is_err()
        );
        frames[0]["init"]["cwd"] = json!(host_dir(&cwd()).unwrap());
        frames[1]["result"]["denied_actions"] = json!([{"action":"private"}]);
        let err = Wire::new(input(&frames), Vec::new())
            .agy(&cwd(), Some(p), "q")
            .unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
        frames[1]["result"]["denied_actions"] = json!([]);
        assert!(
            Wire::new(input(&frames), Vec::new())
                .agy(&cwd(), Some(p), "q")
                .is_ok()
        );
    }

    #[test]
    fn rejects_transport_echoes_but_preserves_ordinary_text() {
        for v in [
            json!("[HIAI] 项目协作消息 123"),
            json!(r"& 'D:\app\hiai.exe' --project example read 123"),
            json!(r#"{"id":"1","sender":"a","to":"b","route":"accepted"}"#),
            json!("HIAI waiting x via reply_signal"),
        ] {
            assert!(text(&v).is_err());
        }
        assert_eq!(
            text(&json!("HIAI 支持会话复用")).unwrap(),
            "HIAI 支持会话复用"
        );
    }

    #[test]
    fn late_or_failed_registration_cannot_release_the_reader() {
        let p = Peer::new(Host::Codex, ID).unwrap();
        let (tx, rx) = mpsc::channel();
        let (ack, gate) = mpsc::sync_channel(1);
        tx.send(ExchangeEvent::Opened(p, ack)).unwrap();
        assert!(collect(rx, Instant::now(), |_| panic!("expired callback")).is_err());
        assert!(gate.recv().is_err());
        let (tx, rx) = mpsc::channel();
        let (ack, gate) = mpsc::sync_channel(1);
        tx.send(ExchangeEvent::Opened(p, ack)).unwrap();
        assert!(
            collect(rx, Instant::now() + Duration::from_secs(1), |_| bail!(
                "db failure"
            ))
            .is_err()
        );
        assert!(gate.recv().is_err());
    }

    #[test]
    fn registration_is_synchronous_and_precedes_ack() {
        let p = Peer::new(Host::AgyCli, ID).unwrap();
        let (tx, rx) = mpsc::channel();
        let (ack, gate) = mpsc::sync_channel(1);
        tx.send(ExchangeEvent::Opened(p, ack)).unwrap();
        tx.send(ExchangeEvent::Finished(Ok((p, "answer".to_string()))))
            .unwrap();
        let mut saved = None;
        let got = collect(rx, Instant::now() + Duration::from_secs(1), |actual| {
            assert!(matches!(gate.try_recv(), Err(mpsc::TryRecvError::Empty)));
            saved = Some(actual);
            Ok(())
        })
        .unwrap();
        assert_eq!(saved, Some(got.0));
        assert!(gate.try_recv().is_ok());
    }

    #[test]
    fn receiver_bounds_and_local_exclusion() {
        let frame = vec![b' '; MAX_FRAME as usize + 1];
        assert!(Wire::new(Cursor::new(frame), Vec::new()).recv().is_err());
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".hiai")).unwrap();
        let peer = Peer::new(Host::Codex, ID).unwrap();
        let guard = lock_peer(dir.path(), peer).unwrap();
        assert!(lock_peer(dir.path(), peer).is_err());
        drop(guard);
        assert!(lock_peer(dir.path(), peer).is_ok());
        assert!(
            exchange(
                dir.path(),
                Host::Agy,
                None,
                "not sent",
                Duration::from_secs(1)
            )
            .is_err()
        );
        assert!(
            exchange(
                dir.path(),
                Host::AgyCli,
                Some(peer),
                "not sent",
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
}
