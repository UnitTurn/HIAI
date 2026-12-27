//! Guard explicit, offline repairs. A before-image proves the identity of an
//! attempted insertion, not its commit or the user's consent to restore it.
use crate::{
    codex_sidebar::plain,
    identity::{Host, Peer},
};
use anyhow::{Context, Result, ensure};
use serde::{
    Deserialize,
    de::{MapAccess, Visitor},
};
use std::{collections::BTreeMap, fmt, fs::OpenOptions, io::Read, marker::PhantomData, path::Path};
use uuid::{Uuid, Variant};

const MAX_RECEIPT: u64 = 32 * 1024 * 1024;
const MAX_SETTING: usize = 16 * 1024 * 1024;

#[cfg(any(windows, test))]
fn is_desktop(name: &str) -> bool {
    name.eq_ignore_ascii_case("ChatGPT.exe") || name.eq_ignore_ascii_case("Codex.exe")
}

#[cfg(windows)]
pub fn desktop_running() -> Result<bool> {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    // SAFETY: the snapshot requests process entries only. Once valid, its
    // handle is uniquely owned and closed on every return path.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE || raw.is_null() {
        return Err(io::Error::last_os_error()).context("无法建立进程快照，未执行修复");
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut row = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle outlives both calls. dwSize describes a writable,
    // initialized entry; szExeFile is read only within the returned array.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut row) } == 0 {
        return Err(io::Error::last_os_error()).context("无法开始进程枚举，未执行修复");
    }
    loop {
        let n = row
            .szExeFile
            .iter()
            .position(|&v| v == 0)
            .context("进程名称不完整，未执行修复")?;
        if is_desktop(&String::from_utf16_lossy(&row.szExeFile[..n])) {
            return Ok(true);
        }
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut row) } == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(false);
            }
            return Err(e).context("进程枚举未完成，未执行修复");
        }
    }
}

#[cfg(not(windows))]
pub fn desktop_running() -> Result<bool> {
    anyhow::bail!("此离线修复仅支持 Windows，无法确认桌面程序已退出")
}

fn v4(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| {
        id.get_version_num() == 4 && id.get_variant() == Variant::RFC4122 && id.to_string() == s
    })
}

fn basename(filename: &str) -> Result<()> {
    let (timestamp, nonce) = filename
        .strip_prefix("codex-sidebar-")
        .and_then(|s| s.strip_suffix(".json"))
        .and_then(|s| s.split_once('-'))
        .context("请显式指定 HIAI 侧栏备份文件名")?;
    ensure!(
        timestamp
            .parse::<i64>()
            .is_ok_and(|n| n > 0 && n.to_string() == timestamp)
            && v4(nonce),
        "只接受 codex-sidebar-时间戳-UUID.json 文件名，不能包含路径"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema: u32,
    created_ms: i64,
    legacy: String,
    project: String,
    thread: String,
    before: Before,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Before {
    #[serde(rename = "local-projects")]
    projects: String,
    #[serde(rename = "app-server-project-id-by-legacy-project-id-by-host")]
    mapping: String,
    #[serde(rename = "project-order")]
    order: String,
    #[serde(rename = "thread-project-assignments")]
    assignments: String,
    // The original writer only saved keys that would be changed. A pre-existing
    // local host entry may already have been present for this new thread.
    #[serde(rename = "thread-project-membership-host-ids")]
    hosts: Option<String>,
}

// A duplicate JSON key could hide an earlier project or assignment. Do not use
// the normal last-write-wins conversion for keyed before-images.
struct Entries<T>(BTreeMap<String, T>);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entries<T> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Entries<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("唯一键对象")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map.next_entry::<String, T>()? {
                    if out.insert(k, v).is_some() {
                        return Err(serde::de::Error::custom("备份含重复键"));
                    }
                }
                Ok(Entries(out))
            }
        }
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

fn setting<'a, T: Deserialize<'a>>(raw: &'a str) -> Result<T> {
    ensure!(raw.len() <= MAX_SETTING, "备份中的单项设置过大");
    serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("备份中的侧栏索引格式异常"))
}

#[derive(Deserialize)]
struct LocalProject {
    id: String,
}

#[derive(Deserialize)]
struct Assignment {
    #[serde(rename = "projectId")]
    project_id: Option<String>,
}

fn verify(snapshot: Snapshot, host: &str, canonical: &str, peer: Peer) -> Result<String> {
    ensure!(
        snapshot.schema == 1 && snapshot.created_ms > 0,
        "不支持的侧栏备份版本或时间"
    );
    let app = Uuid::parse_str(canonical).context("原生项目 ID 无效")?;
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil() && snapshot.thread == peer.id.to_string(),
        "备份不属于指定 Codex 会话"
    );
    ensure!(
        !app.is_nil() && app.to_string() == canonical && snapshot.project == canonical,
        "备份不属于指定原生项目"
    );
    ensure!(
        v4(&snapshot.legacy)
            && snapshot.legacy != canonical
            && snapshot.legacy != snapshot.thread
            && app != peer.id,
        "备份中的原侧栏 ID 无效"
    );
    let old = Uuid::parse_str(&snapshot.legacy)?;
    let was_old = |id: &str| Uuid::parse_str(id).ok() == Some(old);
    let was_thread = |id: &str| Uuid::parse_str(id).ok() == Some(peer.id);
    let data = snapshot.before;
    let entries: Entries<LocalProject> = setting(&data.projects)?;
    ensure!(
        entries
            .0
            .iter()
            .all(|(key, row)| key == &row.id && !was_old(key)),
        "原侧栏 ID 在备份前已存在或项目记录异常"
    );
    let maps: Entries<Entries<String>> = setting(&data.mapping)?;
    ensure!(
        host.strip_prefix("local:").is_some_and(|v| !v.is_empty()),
        "不是本机桌面主机"
    );
    let local = maps.0.get(host).context("备份不含本机主机的侧栏映射")?;
    ensure!(
        local.0.iter().all(|(key, value)| !was_old(key)
            && !was_old(value)
            && Uuid::parse_str(value).ok() != Some(app)),
        "备份前已有相关项目映射，不能作为创建证明"
    );
    let order: Vec<String> = setting(&data.order)?;
    ensure!(
        !order.iter().any(|id| was_old(id)),
        "原侧栏 ID 已存在于旧排序"
    );
    let assigned: Entries<Assignment> = setting(&data.assignments)?;
    ensure!(
        assigned
            .0
            .iter()
            .all(|(key, row)| !was_thread(key) && !row.project_id.as_deref().is_some_and(was_old)),
        "备份前已有相关会话归属，拒绝重新分配"
    );
    if let Some(raw) = data.hosts {
        let hosts: Entries<String> = setting(&raw)?;
        ensure!(
            !hosts.0.keys().any(|id| was_thread(id)),
            "备份中的主机登记与创建流程不一致"
        );
    }
    Ok(snapshot.legacy)
}

/// Read only the explicitly named schema-1 before-image. No directory search,
/// desktop writes, or user intent are implied by a successful verification.
pub fn receipt(
    dir: &Path,
    filename: &str,
    host: &str,
    canonical: &str,
    peer: Peer,
) -> Result<String> {
    basename(filename)?;
    let dir = crate::routing::local_root(dir).context("备份目录不是安全的本地目录")?;
    plain(&dir, true)?;
    let path = dir.join(filename);
    plain(&path, false)?;
    let mut options = OpenOptions::new();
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
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_RECEIPT,
        "备份不是普通文件或超过 32 MiB"
    );
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: use only the open file's metadata. The handle and output are
        // alive for the entire call; no second path lookup is needed.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error()).context("无法核实备份文件类型");
        }
        ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && info.nNumberOfLinks == 1,
            "备份不接受重解析点或硬链接"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "备份不接受硬链接");
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_RECEIPT, "备份超过 32 MiB");
    let data = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("指定文件不是 HIAI 完整的侧栏创建备份"))?;
    verify(data, host, canonical, peer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;

    const HOST: &str = r"local:C:\Test\codex";
    const APP: &str = "aaaaaaaa-1111-4111-9111-000000000001";
    const LEGACY: &str = "bbbbbbbb-2222-4222-b222-000000000002";
    const THREAD: &str = "01900000-0000-7000-9000-000000000005";
    const FILENAME: &str = "codex-sidebar-1800000000000-eeeeeeee-6666-4666-b666-000000000006.json";
    const MAPPING: &str = "app-server-project-id-by-legacy-project-id-by-host";
    const ASSIGN: &str = "thread-project-assignments";
    const HOSTS: &str = "thread-project-membership-host-ids";

    fn peer() -> Peer {
        Peer::new(Host::Codex, THREAD).unwrap()
    }

    fn sample() -> Value {
        json!({
            "schema":1,"created_ms":1800000000001_i64,"legacy":LEGACY,"project":APP,"thread":THREAD,
            "before":{
                "local-projects":json!({"old":{"id":"old","rootPaths":["D:/other"],"name":"留存"}}).to_string(),
                (MAPPING):json!({(HOST):{"old":"other"}}).to_string(),
                "project-order":json!(["old"]).to_string(),
                (ASSIGN):json!({"another":{"projectKind":"local","projectId":"old"}}).to_string(),
                (HOSTS):json!({"another":"local"}).to_string()
            }
        })
    }

    fn accepts(v: &Value) -> bool {
        serde_json::from_value::<Snapshot>(v.clone())
            .is_ok_and(|s| verify(s, HOST, APP, peer()).is_ok())
    }

    #[test]
    fn conservative_executable_names() {
        for n in ["ChatGPT.exe", "chatgpt.EXE", "Codex.exe", "codex.exe"] {
            assert!(is_desktop(n));
        }
        for n in ["hiai.exe", "mycodex.exe", "ChatGPT.exe.old"] {
            assert!(!is_desktop(n));
        }
    }

    #[test]
    fn accepts_only_an_explicit_matching_original_backup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = tmp.path().join(FILENAME);
        let original = serde_json::to_vec(&sample())?;
        fs::write(&p, &original)?;
        assert_eq!(receipt(tmp.path(), FILENAME, HOST, APP, peer())?, LEGACY);
        assert_eq!(fs::read(&p)?, original);
        assert!(receipt(tmp.path(), FILENAME, "local:other", APP, peer()).is_err());
        assert!(receipt(tmp.path(), FILENAME, HOST, THREAD, peer()).is_err());
        assert!(
            receipt(
                tmp.path(),
                FILENAME,
                HOST,
                APP,
                Peer {
                    host: Host::Agy,
                    ..peer()
                }
            )
            .is_err()
        );
        assert!(
            receipt(
                tmp.path(),
                FILENAME,
                HOST,
                APP,
                Peer {
                    id: Uuid::new_v4(),
                    ..peer()
                }
            )
            .is_err()
        );
        let mut preexisting_host = sample();
        preexisting_host["before"]
            .as_object_mut()
            .unwrap()
            .remove(HOSTS);
        assert!(accepts(&preexisting_host));
        Ok(())
    }

    #[test]
    fn blocks_wrong_schema_partial_state_and_preexisting_ownership() {
        let mut bad = sample();
        bad["schema"] = json!(2);
        assert!(!accepts(&bad));
        bad = sample();
        bad["legacy"] = json!("legacy-slug");
        assert!(!accepts(&bad));
        for missing in ["local-projects", MAPPING, "project-order", ASSIGN] {
            let mut bad = sample();
            bad["before"].as_object_mut().unwrap().remove(missing);
            assert!(!accepts(&bad));
        }
        for (key, prior) in [
            ("local-projects", json!({(LEGACY):{"id":LEGACY}})),
            (MAPPING, json!({(HOST):{(LEGACY):"other"}})),
            (MAPPING, json!({(HOST):{"other":APP}})),
            ("project-order", json!([LEGACY.to_uppercase()])),
            (ASSIGN, json!({(THREAD):{"projectId":"old"}})),
            (ASSIGN, json!({"other":{"projectId":LEGACY}})),
            (HOSTS, json!({(THREAD):"local"})),
        ] {
            let mut bad = sample();
            bad["before"][key] = json!(prior.to_string());
            assert!(!accepts(&bad), "accepted occupied {key}");
        }
        bad = sample();
        bad["before"][ASSIGN] = json!(r#"{"other":{},"other":{}}"#);
        assert!(!accepts(&bad));
    }

    #[test]
    fn rejects_implicit_paths_oversize_and_hard_links() -> Result<()> {
        for s in [
            "",
            "..",
            "codex-sidebar-1-latest.json",
            &format!("../{FILENAME}"),
            &format!(r"C:\tmp\{FILENAME}"),
            &format!(r"..\{FILENAME}"),
            &FILENAME.replace("1800000000000", "-1"),
            &FILENAME.replace(".json", ".json.bak"),
        ] {
            assert!(basename(s).is_err(), "{s}");
        }
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join(FILENAME);
        fs::write(&path, serde_json::to_vec(&sample())?)?;
        let copy = tmp.path().join("link");
        match fs::hard_link(&path, &copy) {
            Ok(()) => {
                assert!(receipt(tmp.path(), FILENAME, HOST, APP, peer()).is_err());
                fs::remove_file(&copy)?;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
                ) =>
            {
                // Some restricted test environments prohibit creating hard links.
                eprintln!("Hard-link fixture unavailable: {e}");
            }
            Err(e) => return Err(e.into()),
        }
        OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(MAX_RECEIPT + 1)?;
        assert!(receipt(tmp.path(), FILENAME, HOST, APP, peer()).is_err());
        Ok(())
    }
}
