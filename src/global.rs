//! A global hook is installed once. Mailboxes are individually opted in.
//! Seeing a .hiai directory in an arbitrary checkout is never sufficient.
use crate::{identity::Host, routing, setup, store::Store};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const MARKER: &str = ".hiai/global-id";
const ORIGIN: &str = "global-origin.txt";

pub struct Profile {
    codex_dir: PathBuf,
    agy_dir: PathBuf,
    state: PathBuf,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Grant {
    schema: u8,
    pub id: String,
    pub root: PathBuf,
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}
fn plain_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| plain(&m) && m.is_dir())
}

pub(crate) fn small(p: &Path, max: u64) -> Option<Vec<u8>> {
    let md = p.symlink_metadata().ok()?;
    if !plain(&md) || !md.is_file() || md.len() > max {
        return None;
    }
    let mut out = Vec::new();
    File::open(p)
        .ok()?
        .take(max + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() as u64 <= max).then_some(out)
}

// Inspect the original path before canonicalizing or opening SQLite. In particular,
// canonicalizing a junction first would erase the evidence that it was a junction.
fn local_root(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        env::current_dir()?.join(path)
    };
    routing::local_root(&absolute)
        .context("全局接入仅支持普通本地目录，不支持网络盘、父目录跳转或重解析点")
}

pub(crate) fn check_existing(path: &Path, dir: bool) -> Result<()> {
    match path.symlink_metadata() {
        Ok(m) => ensure!(
            plain(&m) && if dir { m.is_dir() } else { m.is_file() },
            "授权路径包含链接或文件类型不符 {}",
            path.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

pub(crate) fn enrollment_lock(root: &Path) -> Result<File> {
    let path = root.join(".hiai/enroll.lock");
    check_existing(&path, false)?;
    let f = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    f.try_lock()
        .context("此项目正在更新全局接入状态，请稍后再试")?;
    Ok(f)
}

pub(crate) fn write(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let parent = path.parent().context("无效的授权文件位置")?;
    ensure!(plain_dir(parent), "授权目录必须是普通目录");
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}
impl Profile {
    pub(crate) fn user_files(&self) -> &Path {
        &self.state
    }

    // Health routing belongs to this user, outside every checkout. Projects
    // cannot enable alerts simply by containing a configuration file.
    pub(crate) fn health_bytes(&self) -> Result<Option<Vec<u8>>> {
        check_existing(&self.state, true)?;
        let file = self.state.join("health.json");
        check_existing(&file, false)?;
        if !file.try_exists()? {
            return Ok(None);
        }
        Ok(Some(
            small(&file, 1024 * 1024).context("巡检状态不可读或超过限制")?,
        ))
    }

    pub(crate) fn save_health(&self, data: &[u8], changed: bool) -> Result<()> {
        let file = self.state.join("health.json");
        check_existing(&self.state, true)?;
        check_existing(&file, false)?;
        ensure!(data.len() <= 1024 * 1024, "巡检记录超过限制");
        write(&file, data, true)?;
        if changed {
            // The workbench watches the existing registry or, before the
            // first enrollment, its parent. Do not depend on an open tab to
            // re-register the watcher when the first project appears.
            for dir in [self.state.clone(), self.grants()] {
                if plain_dir(&dir)
                    && let Ok(file) = NamedTempFile::new_in(&dir)
                {
                    let _ = file.persist(dir.join("health.pulse"));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn lock_health(&self) -> Result<File> {
        ensure!(
            plain_dir(&self.state),
            "请先在接收运维通知的项目执行 hiai init"
        );
        let path = self.state.join("health.lock");
        check_existing(&path, false)?;
        let guard = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        guard.try_lock().context("另一工作台正在更新巡检状态")?;
        Ok(guard)
    }

    pub(crate) fn has_board(&self, port: u16) -> bool {
        port > 0
            && plain_dir(&self.state)
            && self
                .state
                .join(format!("board-{port}.key"))
                .symlink_metadata()
                .is_ok_and(|m| plain(&m) && m.is_file() && m.len() == 64)
    }

    pub(crate) fn hooks_ok(&self, root: &Path, host: Host) -> bool {
        if setup::has_project_handlers(root, host) {
            return setup::healthy(root, host, None);
        }
        let Ok(Some(bytes)) = self.origin_for_health() else {
            return false;
        };
        let Some(base) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.lines().next())
        else {
            return false;
        };
        let dir = if host == Host::Codex {
            &self.codex_dir
        } else {
            &self.agy_dir
        };
        self.current(root).is_some() && setup::healthy(dir, host, Some(base))
    }
    fn origin_for_health(&self) -> Result<Option<Vec<u8>>> {
        check_existing(&self.state, true)?;
        Ok(small(&self.state.join(ORIGIN), 65536))
    }

    pub fn discover() -> Result<Self> {
        let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .context("无法确定当前用户目录")?;
        let codex_dir = env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        ensure!(codex_dir.is_absolute(), "CODEX_HOME 需为绝对路径");
        Ok(Self {
            codex_dir,
            agy_dir: home.join(".gemini/config"),
            state: home.join(".hiai-user"),
        })
    }

    pub fn install(&self, remove: bool, dry_run: bool) -> Result<Value> {
        setup::apply_global(&self.codex_dir, &self.agy_dir, &self.state, remove, dry_run)
    }

    pub fn installed(&self) -> bool {
        plain_dir(&self.state)
            && small(&self.state.join(ORIGIN), 65536).is_some_and(|b| !b.is_empty())
    }

    pub(crate) fn grants(&self) -> PathBuf {
        self.state.join("projects")
    }

    /// Only a standalone board with an explicit port reuses a capability.
    /// It is separate from project grants and from all management credentials.
    pub(crate) fn board_key(&self, port: u16) -> Result<String> {
        ensure!(port != 0, "临时看板不保存访问凭据");
        match fs::create_dir(&self.state) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e).context("无法准备只读看板目录"),
        }
        let dir = local_root(&self.state)?;
        let path = dir.join(format!("board-{port}.key"));
        if let Err(e) = path.symlink_metadata() {
            ensure!(
                e.kind() == std::io::ErrorKind::NotFound,
                "无法核对只读看板凭据"
            );
            let mut tmp = NamedTempFile::new_in(&dir)?;
            write!(
                tmp,
                "{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            )?;
            tmp.as_file().sync_all()?;
            if let Err(e) = tmp.persist_noclobber(&path) {
                ensure!(
                    e.error.kind() == std::io::ErrorKind::AlreadyExists,
                    "无法保存只读看板凭据"
                );
            }
        }
        let origin = path.symlink_metadata()?;
        ensure!(
            plain(&origin) && origin.is_file() && origin.len() == 64,
            "只读看板凭据文件异常，未覆盖"
        );
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            };
            options
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ);
        }
        let file = options.open(&path)?;
        let md = file.metadata()?;
        ensure!(
            plain(&md) && md.is_file() && md.len() == 64,
            "看板凭据在读取时发生变化"
        );
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: both the borrowed handle and the output remain valid until the call returns.
            let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
            ensure!(
                read != 0 && info.nNumberOfLinks == 1,
                "只读看板凭据不能是硬链接"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                md.mode() & 0o077 == 0
                    && md.nlink() == 1
                    && md.dev() == origin.dev()
                    && md.ino() == origin.ino(),
                "只读看板凭据必须为当前用户独享"
            );
        }
        let mut bytes = Vec::with_capacity(64);
        file.take(65).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit),
            "只读看板凭据格式异常，未覆盖"
        );
        Ok(String::from_utf8(bytes)?)
    }

    pub(crate) fn grant(&self, id: Uuid) -> Option<Grant> {
        if id.is_nil() || !plain_dir(&self.state) || !plain_dir(&self.grants()) {
            return None;
        }
        let path = self.grants().join(format!("{id}.json"));
        let grant: Grant = serde_json::from_slice(&small(&path, 128 * 1024)?).ok()?;
        (grant.schema == 1 && grant.id == id.to_string() && grant.root.is_absolute())
            .then_some(grant)
    }

    pub(crate) fn registrations(&self) -> Result<(Vec<Grant>, usize)> {
        let mut rows = Vec::new();
        let mut invalid = 0;
        check_existing(&self.state, true)?;
        check_existing(&self.grants(), true)?;
        if self.grants().try_exists()? {
            for entry in fs::read_dir(self.grants())? {
                let path = entry?.path();
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let record = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .filter(|id| path == self.grants().join(format!("{id}.json")))
                    .and_then(|id| self.grant(id));
                match record {
                    Some(grant) => rows.push(grant),
                    None => invalid += 1,
                }
            }
        }
        Ok((rows, invalid))
    }

    pub(crate) fn registered_id(&self, root: &Path) -> Option<String> {
        self.current(root)?.file_stem()?.to_str().map(str::to_owned)
    }

    // UI removal is scoped to a verified registry ID, never to a filesystem
    // path supplied by a browser. An old entry cannot revoke a new enrollment.
    pub(crate) fn remove_registration(&self, id: Uuid, expected: &Path) -> Result<()> {
        let _lock = if routing::local_root(expected).as_deref() == Some(expected)
            && plain_dir(&expected.join(".hiai"))
            && self.registered_id(expected).as_deref() == Some(&id.to_string())
        {
            Some(enrollment_lock(expected)?)
        } else {
            None
        };
        ensure!(
            self.grant(id).is_some_and(|g| g.root == expected),
            "登记已变化，请刷新项目库"
        );
        fs::remove_file(self.grants().join(format!("{id}.json")))?;
        Ok(())
    }

    pub fn preflight(&self, path: &Path) -> Result<PathBuf> {
        if !self.installed() {
            return Ok(path.to_owned());
        }
        self.checked_root(path)
    }

    pub(crate) fn checked_root(&self, path: &Path) -> Result<PathBuf> {
        let root = local_root(path)?;
        check_existing(&self.state, true)?;
        check_existing(&self.grants(), true)?;
        let dir = root.join(".hiai");
        check_existing(&dir, true)?;
        for name in [
            "mail.sqlite3",
            "mail.sqlite3-wal",
            "mail.sqlite3-shm",
            "mail.sqlite3-journal",
            ".gitignore",
            "enroll.lock",
            "global-id",
        ] {
            check_existing(&dir.join(name), false)?;
        }
        let marker = root.join(MARKER);
        if marker.try_exists()? {
            ensure!(
                small(&marker, 36)
                    .and_then(|b| Uuid::parse_str(std::str::from_utf8(&b).ok()?).ok())
                    .is_some(),
                "项目授权标记异常，未创建收件箱"
            );
        }
        Ok(root)
    }

    fn current(&self, root: &Path) -> Option<PathBuf> {
        if !plain_dir(&root.join(".hiai")) || !plain_dir(&self.state) || !plain_dir(&self.grants())
        {
            return None;
        }
        let token = small(&root.join(MARKER), 36)?;
        let id = Uuid::parse_str(std::str::from_utf8(&token).ok()?).ok()?;
        if id.is_nil() || id.to_string().as_bytes() != token.as_slice() {
            return None;
        }
        let path = self.grants().join(format!("{id}.json"));
        let saved: Grant = serde_json::from_slice(&small(&path, 128 * 1024)?).ok()?;
        (saved.schema == 1 && id.to_string() == saved.id && saved.root == root).then_some(path)
    }

    /// Only explicit enrollment may authorize a canonical root. Copied projects receive
    /// fresh identities without overwriting the grant belonging to the source.
    pub fn enroll(&self, root: &Path) -> Result<bool> {
        if !self.installed() {
            return Ok(false);
        }
        self.enroll_project(root)
    }

    // The workbench also supports explicit registration before the optional
    // global hooks have been installed. Browsing never calls this function.
    pub(crate) fn enroll_project(&self, root: &Path) -> Result<bool> {
        ensure!(
            routing::from_dir(root).as_deref() == Some(root),
            "全局接入仅支持已初始化的普通本地目录"
        );
        check_existing(&self.state, true)?;
        check_existing(&self.grants(), true)?;
        let marker = root.join(MARKER);
        fs::create_dir_all(self.grants())?;
        ensure!(plain_dir(&self.grants()), "全局授权目录不能是链接");
        let _lock = enrollment_lock(root)?;
        if self.current(root).is_some() {
            return Ok(true);
        }
        if marker.try_exists()? {
            ensure!(
                small(&marker, 36)
                    .and_then(|b| Uuid::parse_str(std::str::from_utf8(&b).ok()?).ok())
                    .is_some(),
                "项目授权标记异常，未覆盖"
            );
        }
        let id = Uuid::new_v4();
        let record = self.grants().join(format!("{id}.json"));
        write(
            &record,
            &serde_json::to_vec(&Grant {
                schema: 1,
                id: id.to_string(),
                root: root.to_owned(),
            })?,
            false,
        )
        .context("无法写入用户级项目授权，请在有权写入用户目录的终端运行 hiai init")?;
        if let Err(e) = write(&marker, id.to_string().as_bytes(), true) {
            let _ = fs::remove_file(record);
            return Err(e);
        }
        // The grant file is visible before the matching project marker.
        // Wake existing boards again once both sides can be resolved.
        if let Ok(signal) = NamedTempFile::new_in(self.grants()) {
            let _ = signal.persist(self.grants().join("grants.pulse"));
        }
        Ok(true)
    }

    /// Revocation touches only this exact matching user-owned grant.
    pub fn detach(&self, root: &Path) -> Result<Value> {
        let root = local_root(root)?;
        let _lock = if plain_dir(&root.join(".hiai"))
            && (root.join(MARKER).try_exists()? || root.join(".hiai/enroll.lock").try_exists()?)
        {
            Some(enrollment_lock(&root)?)
        } else {
            None
        };
        let path = self.current(&root);
        if let Some(p) = &path {
            fs::remove_file(p)?;
        }
        Ok(
            json!({"project":root,"revoked":path.is_some(),"mail_preserved":true,
            "scope":"global","note":"保留项目钩子和消息。已运行中的钩子可在当前等待结束后退出。"}),
        )
    }

    pub fn doctor(&self, root: &Path) -> Value {
        let installed = self.installed();
        let registered = self.current(root).is_some();
        let initialized = routing::from_dir(root).as_deref() == Some(root);
        let route = |host| {
            if setup::has_project_handlers(root, host) {
                "project"
            } else if installed && registered && initialized {
                "global"
            } else {
                "none"
            }
        };
        json!({"project":root,"initialized":initialized,"global_install_record":installed,
            "project_authorized":registered,"codex_route":route(Host::Codex),"agy_route":route(Host::Agy),
            "trust":"请在宿主中核对钩子信任与启用状态；此处仅判断 HIAI 路由。"})
    }

    pub fn mailbox(&self, host: Host, payload: &[u8]) -> Result<Option<Store>> {
        if !self.installed() {
            return Ok(None);
        }
        let Some(root) = routing::candidate(host, payload) else {
            return Ok(None);
        };
        if self.current(&root).is_none() || setup::has_project_handlers(&root, host) {
            return Ok(None);
        }
        Ok(Some(Store::open_registered(&root)?))
    }

    pub fn still_enabled(&self, root: &Path, host: Host) -> bool {
        self.installed() && self.current(root).is_some() && !setup::has_project_handlers(root, host)
    }
}

#[cfg(test)]
mod board_tests {
    use super::*;

    #[test]
    fn only_fixed_ports_reuse_a_private_board_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = Profile {
            state: dir.path().join("state"),
            codex_dir: dir.path().join("c"),
            agy_dir: dir.path().join("a"),
        };
        assert!(p.board_key(0).is_err());
        assert!(!p.state.exists());
        let key = p.board_key(17472)?;
        assert_eq!(key.len(), 64);
        assert!(key == p.board_key(17472)?);
        assert!(key != p.board_key(17473)?);
        let path = p.state.join("board-17472.key");
        fs::write(&path, "unexpected")?;
        assert!(p.board_key(17472).is_err());
        assert_eq!(fs::read_to_string(path)?, "unexpected");
        if fs::hard_link(
            p.state.join("board-17473.key"),
            p.state.join("board-17474.key"),
        )
        .is_ok()
        {
            assert!(p.board_key(17474).is_err());
        }
        Ok(())
    }
}
