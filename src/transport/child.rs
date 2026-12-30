//! Bounded execution shared by verified local host commands.
use super::NativeOutcome;
use crate::identity::Peer;
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, Read},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

const CHILD_TIMEOUT: Duration = Duration::from_secs(20);

/// Capture bounded stdout for protocol validation, never dump a command or credentials.
pub fn run_child(command: Command, kind: &'static str) -> Result<Vec<u8>> {
    run_child_with_timeout(command, kind, CHILD_TIMEOUT)
}

pub fn run_child_with_timeout(
    command: Command,
    kind: &'static str,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let deadline = Instant::now() + timeout.min(CHILD_TIMEOUT);
    let child = spawn_child(command, kind, deadline)?;
    child_output(child, kind, deadline)
}

fn expired(kind: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("{kind} 通知结果不确定"))
}

fn spawn_child(mut command: Command, kind: &'static str, deadline: Instant) -> Result<Child> {
    if Instant::now() >= deadline {
        return Err(expired(kind).into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("{kind} 启动失败"))
}

fn child_output(mut child: Child, kind: &'static str, deadline: Instant) -> Result<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let stdout = child.stdout.take().context("宿主没有输出流")?;
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = std::thread::Builder::new().spawn(move || {
        let mut buf = Vec::new();
        let read = stdout.take(LIMIT + 1).read_to_end(&mut buf).map(|_| buf);
        let _ = tx.send(read);
    });
    let stop = |child: &mut Child| {
        let _ = child.kill();
        let _ = child.wait_timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1)),
        );
    };
    if let Err(e) = reader {
        stop(&mut child);
        return Err(e.into());
    }
    let status = match child.wait_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Some(status)) => status,
        Ok(None) => {
            stop(&mut child);
            return Err(expired(kind).into());
        }
        Err(e) => {
            stop(&mut child);
            return Err(e.into());
        }
    };
    ensure!(
        status.success(),
        "{kind} 执行失败，退出码 {:?}，请确认安装和登录状态",
        status.code()
    );
    // A grandchild may retain the pipe after the direct child exits.
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => expired(kind),
            mpsc::RecvTimeoutError::Disconnected => io::Error::other("无法读取宿主结果"),
        })??;
    ensure!(bytes.len() as u64 <= LIMIT, "宿主返回数据超出限制");
    Ok(bytes)
}

#[test]
fn exhausted_child_budget_spawns_nothing() {
    let err = run_child_with_timeout(Command::new("hiai-not-executable"), "test", Duration::ZERO)
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::TimedOut
    );
}

/// Stdio::null sets a child's standard handles. On Windows it does not
/// prevent copies of the caller's inheritable pipe handles from also being
/// inherited. A background consumer could otherwise hold the sender's
/// stdout open until the model finishes. Only change our process's copies.
#[cfg(windows)]
pub(crate) fn private_stdio_pipes() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    };
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: borrowed standard handles owned by this process. Neither
        // call closes, duplicates or takes ownership of the handle.
        if unsafe {
            GetFileType(handle) == FILE_TYPE_PIPE
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
        } {
            return Err(io::Error::last_os_error()).context("无法隔离后台进程的收发管道");
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn background_reader_cannot_hold_the_senders_output_pipe_open() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
    const KEY: &str = "HIAI_PRIVATE_PIPE_TEST_CHILD";
    if std::env::var_os(KEY).is_none() {
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "transport::child::background_reader_cannot_hold_the_senders_output_pipe_open",
                "--nocapture",
            ])
            .env(KEY, "1")
            .output()?;
        ensure!(
            status.status.success()
                && String::from_utf8_lossy(&status.stdout).contains("private pipes confirmed"),
            "output handles leaked"
        );
        return Ok(());
    }
    private_stdio_pipes()?;
    for handle in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
        let mut flags = 0;
        // SAFETY: query the current test child's own borrowed handles.
        assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
    }
    println!("private pipes confirmed");
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Receipt {
    pub(super) kind: &'static str,
    pub(super) accepted: &'static str,
    pub(super) matches: fn(&[u8], Peer) -> bool,
}
impl Receipt {
    pub(super) fn classify(self, to: Peer, output: Result<Vec<u8>>) -> NativeOutcome {
        match output {
            Ok(bytes) if (self.matches)(&bytes, to) => NativeOutcome::Accepted(self.accepted),
            Ok(_) => NativeOutcome::Unknown("宿主未返回与目标会话匹配的通知回执".into()),
            Err(e) => NativeOutcome::Unknown(format!("{e:#}")),
        }
    }
}
pub(super) fn submit_with_guard<'a, G>(
    to: Peer,
    cmd: Command,
    receipt: Receipt,
    admit: impl FnOnce() -> Result<(G, Option<rusqlite::Transaction<'a>>)>,
) -> NativeOutcome {
    let kind = receipt.kind;
    let deadline = Instant::now() + CHILD_TIMEOUT;
    // The guard protects only the transition to an externally visible
    // write. It must be dropped before waiting on any host I/O.
    let child = match admit().and_then(|(_guard, stage)| {
        let child = spawn_child(cmd, kind, deadline)?;
        if let Some(tx) = stage {
            let _ = tx.commit();
        }
        Ok(child)
    }) {
        Ok(child) => child,
        Err(e) => return NativeOutcome::NotSent(format!("{e:#}")),
    };
    // Even an immediate non-zero exit can follow a durable host write.
    receipt.classify(to, child_output(child, kind, deadline))
}
