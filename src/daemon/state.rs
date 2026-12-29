//! Private coordination records. Only the caller's profile is consulted.
//! A PID or a stale file never grants ownership or permission to kill a process.
use crate::{
    global::{self, Profile},
    routing,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(super) struct Dir(pub PathBuf);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    generation: Uuid,
    wanted: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub generation: Uuid,
    pub version: String,
    pub supervisor: u32,
    pub worker: Option<u32>,
    pub since_ms: i64,
    pub restarts: u32,
    pub failed: bool,
}

fn checked_dir(path: &Path, create: bool) -> Result<bool> {
    global::check_existing(path, true)?;
    if !path.try_exists()? {
        if !create {
            return Ok(false);
        }
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    global::check_existing(path, true)?;
    ensure!(
        routing::local_root(path).is_some(),
        "后台记录必须位于本机普通目录"
    );
    Ok(true)
}

impl Dir {
    pub fn open(create: bool) -> Result<Option<Self>> {
        let profile = Profile::discover()?;
        let root = profile.user_files();
        let home = root.parent().context("缺少用户目录")?;
        ensure!(routing::local_root(home).is_some(), "用户目录不受支持");
        if !checked_dir(root, create)? {
            return Ok(None);
        }
        let dir = root.join("daemon");
        if !checked_dir(&dir, create)? {
            return Ok(None);
        }
        if create {
            checked_dir(&profile.grants(), true)?;
        }
        Ok(Some(Self(dir)))
    }
    pub fn existing() -> Result<Self> {
        Self::open(false)?.context("后台尚未启动")
    }
    fn file(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && !name.starts_with('.'),
            "无效的后台文件名"
        );
        global::check_existing(&self.0, true)?;
        let path = self.0.join(name);
        global::check_existing(&path, false)?;
        Ok(path)
    }
    pub fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.file(name)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let raw = global::small(&path, 4096).context("无法读取后台状态")?;
        Ok(Some(
            serde_json::from_slice(&raw).context("后台状态无法识别")?,
        ))
    }
    pub fn save<T: Serialize>(&self, name: &str, data: &T) -> Result<()> {
        let path = self.file(name)?;
        global::write(&path, &serde_json::to_vec(data)?, true)
    }
    pub fn lock(&self, name: &str) -> Result<File> {
        let path = self.file(name)?;
        let f = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        f.try_lock().context("另一后台实例正在操作，请稍后重试")?;
        Ok(f)
    }
    pub fn held(&self, name: &str) -> Result<bool> {
        let f = match File::open(self.file(name)?) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match f.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
    pub fn occupied(&self) -> Result<bool> {
        Ok(self.held("supervisor.lock")? || self.held("worker.lock")?)
    }
    pub fn request(&self, generation: Uuid, wanted: bool) -> Result<()> {
        self.save("intent.json", &Intent { generation, wanted })?;
        self.pulse();
        Ok(())
    }
    pub fn wanted(&self, id: Uuid) -> Result<bool> {
        Ok(self
            .read::<Intent>("intent.json")?
            .is_some_and(|s| s.wanted && s.generation == id))
    }
    pub fn publish(&self, r: &Report) -> Result<()> {
        self.save("report.json", r)?;
        self.pulse();
        Ok(())
    }
    pub fn report(&self) -> Result<Option<Report>> {
        self.read("report.json")
    }
    pub fn pulse(&self) {
        // Wake both pre-enrollment and current workbenches. The file contains
        // no action, arguments or identity and is never trusted as state.
        if let Some(root) = self.0.parent() {
            for base in [root.to_owned(), root.join("projects")] {
                let _ = global::write(&base.join("daemon.pulse"), &[], true);
            }
        }
        let _ = global::write(&self.0.join("state.pulse"), &[], true);
    }
}
