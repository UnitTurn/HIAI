//! Wakeups contain no messages. Watch first, then inspect SQLite, then block on OS events.
use crate::identity::Peer;
use anyhow::{Context, Result, ensure};
use notify::{RecursiveMode, Watcher};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Seek, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::Instant,
};

pub fn folder(root: &Path, me: Peer) -> Result<PathBuf> {
    let base = root.join(".hiai").join("signals");
    let path = base.join(me.slug());
    fs::create_dir_all(&path)?;
    ensure!(
        path.canonicalize()?.starts_with(root.join(".hiai")),
        "通知目录超出本项目"
    );
    Ok(path)
}

pub fn wake(root: &Path, peer: Peer) -> Result<()> {
    let path = folder(root, peer)?.join("pulse");
    ensure!(!path.is_symlink(), "通知路径不能是链接");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    f.rewind()?;
    f.write_all(uuid::Uuid::new_v4().as_bytes())?;
    Ok(())
}

/// Each receiver owns a fresh, exclusively locked file before publishing its nonce.
/// Senders only take shared, non-creating probes of published leases, never each other's locks.
pub struct Lease {
    pub nonce: String,
    _file: tempfile::NamedTempFile,
}
impl Lease {
    pub fn acquire(root: &Path, peer: Peer) -> Result<Self> {
        let file = tempfile::Builder::new()
            .prefix("receiver-")
            .rand_bytes(24)
            .tempfile_in(folder(root, peer)?)?;
        file.as_file().try_lock()?;
        let nonce = file
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        Ok(Self { nonce, _file: file })
    }
    pub fn alive(root: &Path, peer: Peer, nonce: &str) -> Result<bool> {
        ensure!(
            nonce.starts_with("receiver-")
                && nonce.len() == 33
                && nonce[9..].bytes().all(|x| x.is_ascii_alphanumeric()),
            "无效的接收租约"
        );
        let path = folder(root, peer)?.join(nonce);
        ensure!(!path.is_symlink(), "不能探测链接租约");
        let f = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match f.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

pub struct Events {
    _watch: notify::RecommendedWatcher,
    rx: Receiver<()>,
}
impl Events {
    pub fn subscribe(root: &Path, me: Peer) -> Result<Self> {
        let path = folder(root, me)?;
        let (tx, rx) = mpsc::sync_channel(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Coalescing is intentional: one wake covers all durable messages.
                if event
                    .map(|e| e.paths.is_empty() || e.paths.iter().any(|p| p.ends_with("pulse")))
                    .unwrap_or(true)
                {
                    let _ = tx.try_send(());
                }
            })?;
        watcher.watch(&path, RecursiveMode::NonRecursive)?;
        Ok(Self {
            _watch: watcher,
            rx,
        })
    }
    pub fn wait<T>(
        &self,
        deadline: Instant,
        mut read: impl FnMut(bool) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        loop {
            let last = Instant::now() >= deadline;
            if let Some(val) = read(last)? {
                return Ok(Some(val));
            }
            if last {
                return Ok(None);
            }
            match self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(()) => continue,
                Err(RecvTimeoutError::Timeout) => return read(true),
                Err(e) => return Err(e).context("系统通知通道意外关闭"),
            }
        }
    }
}
