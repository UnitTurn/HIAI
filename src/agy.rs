//! Windows Antigravity Desktop adapter. Only talk to a hub owned by the installed executable.
use crate::identity::{Host, Peer};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

#[cfg(windows)]
pub(crate) const DESKTOP_BIN: &str = "AppData/Local/Programs/antigravity/resources/bin";

#[cfg(windows)]
mod windows {
    use anyhow::{Context, Result, ensure};
    use serde::Deserialize;
    use std::{
        ffi::OsString,
        fs, io,
        os::windows::ffi::OsStringExt,
        path::{Path, PathBuf},
        process::Command,
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
            TCP_TABLE_OWNER_PID_LISTENER,
        },
        Networking::WinSock::AF_INET,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Hub {
        pid: u32,
        http_port: u16,
        csrf_token: String,
        subclient_type: String,
    }

    fn owner_image(pid: u32) -> io::Result<PathBuf> {
        let mut image = vec![0u16; 32768];
        let mut len = image.len() as u32;
        // SAFETY: pass a live handle and buffer with capacity in UTF-16 code units.
        // No process memory is read. Always release the handle before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let ok = QueryFullProcessImageNameW(handle, 0, image.as_mut_ptr(), &mut len);
            let error = io::Error::last_os_error();
            CloseHandle(handle);
            if ok == 0 {
                return Err(error);
            }
        }
        Ok(OsString::from_wide(&image[..len as usize]).into())
    }

    fn owns_loopback(h: &Hub) -> bool {
        let mut len = 0u32;
        // SAFETY: the size probe uses a null output pointer, as required by the API.
        let query = |buf: *mut std::ffi::c_void, len: &mut u32| unsafe {
            GetExtendedTcpTable(buf, len, 0, AF_INET.into(), TCP_TABLE_OWNER_PID_LISTENER, 0)
        };
        if query(ptr::null_mut(), &mut len) != ERROR_INSUFFICIENT_BUFFER {
            return false;
        }
        for _ in 0..3 {
            if len == 0 || len > 16 * 1024 * 1024 {
                return false;
            }
            let mut buf = vec![0u32; (len as usize).div_ceil(4)];
            // The buffer is 4-byte aligned and the entire advertised byte count is allocated.
            match query(buf.as_mut_ptr().cast(), &mut len) {
                ERROR_INSUFFICIENT_BUFFER => continue,
                0 => {}
                _ => return false,
            }
            let count = buf[0] as usize;
            let offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
            let size = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
            if count > (buf.len() * 4).saturating_sub(offset) / size {
                return false;
            }
            // SAFETY: count and offset were checked against the initialized allocation.
            let rows = unsafe {
                std::slice::from_raw_parts(
                    buf.as_ptr().byte_add(offset).cast::<MIB_TCPROW_OWNER_PID>(),
                    count,
                )
            };
            return rows.iter().any(|r| {
                r.dwOwningPid == h.pid
                    && r.dwLocalAddr.to_ne_bytes() == [127, 0, 0, 1]
                    && u16::from_be(r.dwLocalPort as u16) == h.http_port
            });
        }
        false
    }
    fn read_live(path: &Path, exe: &Path) -> Option<Hub> {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 16384 {
            return None;
        }
        let hub: Hub = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if hub.subclient_type != "hub"
            || hub.csrf_token.is_empty()
            || hub.http_port == 0
            || path.file_name()?.to_str()? != format!("hub_{}.json", hub.http_port)
        {
            return None;
        }
        if owner_image(hub.pid).ok()?.canonicalize().ok()?.as_os_str() != exe.as_os_str()
            || !owns_loopback(&hub)
        {
            return None;
        }
        Some(hub)
    }
    pub fn local(project_id: Option<&str>) -> Result<Vec<Command>> {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").context("找不到 USERPROFILE")?);
        let (profile, bin) =
            crate::agy_origin::desktop_paths().context("未找到当前 Windows 账户下的 AGY 桌面版")?;
        ensure!(
            home.canonicalize()? == profile.canonicalize()?,
            "AGY 本地资料目录与 Windows 账户不符"
        );
        let exe = bin
            .join("language_server.exe")
            .canonicalize()
            .context("未找到本机 Antigravity 桌面版 language_server.exe")?;
        let hubs = fs::read_dir(home.join(".gemini/antigravity/daemon"))?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("hub_"))
            .filter_map(|e| read_live(&e.path(), &exe));
        let mut commands = Vec::new();
        for host in hubs {
            let mut c = Command::new(&exe);
            c.arg("agentapi")
                .env(
                    "ANTIGRAVITY_LS_ADDRESS",
                    format!("http://127.0.0.1:{}", host.http_port),
                )
                .env("ANTIGRAVITY_CSRF_TOKEN", host.csrf_token)
                .env("NO_PROXY", "127.0.0.1,localhost");
            super::scope_agentapi(&mut c, project_id)?;
            commands.push(c);
        }
        ensure!(
            !commands.is_empty(),
            "未找到通过回环端口与进程校验的 Antigravity Desktop 服务"
        );
        Ok(commands)
    }
}

fn local(project_id: Option<&str>) -> Result<Vec<Command>> {
    #[cfg(windows)]
    {
        windows::local(project_id)
    }
    #[cfg(not(windows))]
    {
        let _ = project_id;
        bail!("本版原生 AgentAPI 适配器仅支持 Windows")
    }
}

// The endpoint and token are supplied by the verified local hub. Set scope
// before any metadata query is derived from this command, even with many hubs.
fn scope_agentapi(hub: &mut Command, project_id: Option<&str>) -> Result<()> {
    crate::providers::clear_origin(hub);
    hub.env_remove("ANTIGRAVITY_PROJECT_ID");
    if let Some(id) = project_id {
        ensure!(crate::agy_projects::valid_id(id), "AGY 项目 ID 无效");
        hub.env("ANTIGRAVITY_PROJECT_ID", id);
    }
    Ok(())
}

fn unique_hub() -> Result<Command> {
    let mut hubs = local(None)?;
    ensure!(hubs.len() == 1, "AGY 桌面服务不是唯一可确定的实例");
    Ok(hubs.pop().unwrap())
}

#[cfg(windows)]
pub(crate) fn project_channel() -> Result<(u16, String)> {
    let hub = unique_hub()?;
    let value = |key: &str| {
        hub.get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, v)| v)
            .and_then(|v| v.to_str())
    };
    let port = value("ANTIGRAVITY_LS_ADDRESS")
        .and_then(|s| s.strip_prefix("http://127.0.0.1:"))
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .context("AGY 项目服务仅支持已验证的本机端口")?;
    let token = value("ANTIGRAVITY_CSRF_TOKEN")
        .filter(|s| !s.is_empty() && s.len() <= 2048 && s.bytes().all(|c| c.is_ascii_graphic()))
        .context("AGY 项目服务缺少有效凭据")?;
    Ok((port, token.to_owned()))
}

pub fn check_desktop() -> Result<()> {
    unique_hub().map(drop)
}

/// Reject API errors without disclosing response text, local paths or tokens.
fn json_response(bytes: &[u8]) -> Result<Value> {
    let v: Value =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("AgentAPI 未返回有效 JSON"))?;
    for obj in [&v, &v["response"], &v["response"]["newConversation"]] {
        ensure!(
            obj["error"].is_null() || obj["error"] == "",
            "AgentAPI 返回错误，未重试"
        );
    }
    ensure!(v.is_object(), "AgentAPI 返回格式不符");
    Ok(v)
}

fn identify(found: &mut Option<Peer>, id: &Value) -> Result<()> {
    if id.is_null() || id == "" {
        return Ok(());
    }
    let peer = id
        .as_str()
        .and_then(|s| Peer::new(Host::Agy, s).ok())
        .context("AgentAPI 会话 ID 无效")?;
    ensure!(
        found.is_none_or(|p| p == peer),
        "AgentAPI 会话 ID 存在歧义或不匹配"
    );
    *found = Some(peer);
    Ok(())
}

fn direct_ids(found: &mut Option<Peer>, obj: &Value) -> Result<()> {
    for k in ["conversationId", "conversation_id"] {
        identify(found, &obj[k])?;
    }
    Ok(())
}

fn created(bytes: &[u8]) -> Result<Peer> {
    let v = json_response(bytes)?;
    let mut found = None;
    for obj in [&v, &v["response"]] {
        direct_ids(&mut found, obj)?;
        for field in ["newConversation", "new_conversation", "conversation"] {
            let entry = &obj[field];
            if entry.is_string() {
                identify(&mut found, entry)?;
                continue;
            }
            direct_ids(&mut found, entry)?;
            identify(&mut found, &entry["id"])?;
            direct_ids(&mut found, &entry["conversation"])?;
            identify(&mut found, &entry["conversation"]["id"])?;
        }
    }
    found.with_context(|| {
        let fields = |o: &Value| {
            o.as_object()
                .into_iter()
                .flat_map(|m| m.keys())
                .filter(|k| {
                    k.len() <= 28 && k.bytes().all(|c| c.is_ascii_alphabetic() || c == b'_')
                })
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
        };
        format!(
            "AgentAPI 缺少明确的会话编号，未重试。字段 {:?} / {:?} / {:?}",
            fields(&v),
            fields(&v["response"]),
            fields(&v["response"]["newConversation"])
        )
    })
}

fn remember_created(bytes: &[u8], on_id: impl FnOnce(Peer) -> Result<()>) -> Result<Peer> {
    let peer = created(bytes)?;
    on_id(peer)?;
    Ok(peer)
}

fn deadline(timeout: Duration) -> Result<Instant> {
    ensure!(!timeout.is_zero(), "AGY 请求时间不足");
    Ok(Instant::now() + timeout.min(Duration::from_secs(20)))
}

pub fn new_desktop(
    root: &Path,
    project_id: &str,
    title: &str,
    prompt: &str,
    timeout: Duration,
    on_id: impl FnOnce(Peer) -> Result<()>,
) -> Result<Peer> {
    let end = deadline(timeout)?;
    ensure!(
        !title.trim().is_empty() && title.len() <= 1024 && !title.chars().any(char::is_control),
        "AGY 桌面会话标题无效"
    );
    ensure!(
        !prompt.trim().is_empty()
            && prompt.len() <= 16384
            && !prompt.contains('\0')
            && !prompt.starts_with('-'),
        "AGY 初始化消息无效"
    );
    let root = root.canonicalize().context("AGY 项目根目录无效")?;
    ensure!(root.is_dir(), "AGY 项目根目录无效");
    crate::agy_projects::verify_project(
        &root,
        project_id,
        end.saturating_duration_since(Instant::now()),
    )?;
    let mut cmd = unique_hub()?;
    cmd.current_dir(root)
        .env("ANTIGRAVITY_PROJECT_ID", project_id)
        .arg("new-conversation")
        .arg(format!("--title={}", title.trim()))
        .arg(prompt);
    let bytes = crate::transport::run_child_with_timeout(
        cmd,
        "AGY new-conversation",
        end.saturating_duration_since(Instant::now()),
    )?;
    remember_created(&bytes, on_id)
}

// The legacy form only contains metadata. Require a matching local conversation
// record too in that case. Never search nested paths or scan unrelated UUIDs.
fn metadata(bytes: &[u8], peer: Peer) -> Result<bool> {
    let v = json_response(bytes)?;
    let wrapper = &v["response"]["conversationMetadata"];
    let data = &wrapper["metadata"];
    ensure!(data.is_object(), "未获得 AGY 会话元数据");
    let mut found = None;
    for obj in [&v, &v["response"], wrapper, data] {
        direct_ids(&mut found, obj)?;
    }
    identify(&mut found, &wrapper["id"])?;
    identify(&mut found, &data["id"])?;
    if found.is_none()
        && data["parentConversationId"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        identify(&mut found, &data["rootConversationId"])?;
    }
    ensure!(
        found.is_none_or(|id| id == peer),
        "AGY 返回的元数据不属于指定会话"
    );
    Ok(found.is_some())
}

fn project_metadata(data: &Value, expected: &str) -> Result<bool> {
    let mut supplied = false;
    for field in ["projectId", "project_id"] {
        if let Some(actual) = data.get(field) {
            ensure!(
                actual.as_str() == Some(expected),
                "AGY 返回的会话属于其他桌面项目或归属不明，已保留 ID，未重试"
            );
            supplied = true;
        }
    }
    Ok(supplied)
}

pub fn verify_desktop(root: &Path, peer: Peer, project_id: &str, timeout: Duration) -> Result<()> {
    let end = deadline(timeout)?;
    ensure!(
        peer.host == Host::Agy && !peer.id.is_nil(),
        "只能验证 AGY 桌面会话"
    );
    let mut hub = unique_hub()?;
    hub.args(["get-conversation-metadata", &peer.id.to_string()]);
    let response = crate::transport::run_child_with_timeout(
        hub,
        "AGY get-conversation-metadata",
        end.saturating_duration_since(Instant::now()),
    )?;
    let wrapper = json_response(&response)?;
    let data = &wrapper["response"]["conversationMetadata"]["metadata"];
    let assigned = project_metadata(data, project_id)?;
    crate::agy_projects::verify_membership(
        root,
        project_id,
        peer,
        assigned,
        end.saturating_duration_since(Instant::now()),
    )?;
    if !metadata(&response, peer)? {
        let home = std::env::var_os("USERPROFILE").context("缺少 AGY 的本地资料目录")?;
        let db = Path::new(&home)
            .join(".gemini/antigravity/conversations")
            .join(format!("{}.db", peer.id));
        ensure!(
            db.symlink_metadata()
                .is_ok_and(|m| m.file_type().is_file() && m.len() > 0),
            "AGY 未返回直接编号且本地会话尚未就绪"
        );
    }
    Ok(())
}

#[test]
fn explicit_project_mismatch_cannot_be_overridden_by_a_roster() {
    use serde_json::json;
    assert!(project_metadata(&json!({"projectId":"p"}), "p").unwrap());
    assert!(!project_metadata(&json!({}), "p").unwrap());
    for data in [
        json!({"projectId":"other"}),
        json!({"projectId":null}),
        json!({"projectId":"p","project_id":"other"}),
    ] {
        assert!(project_metadata(&data, "p").is_err());
    }
}

fn confirmed_metadata(result: &[u8]) -> bool {
    let Ok(obj) = serde_json::from_slice::<serde_json::Value>(result) else {
        return false;
    };
    if obj.get("error").is_some_and(|v| !v.is_null() && v != "") {
        return false;
    }
    obj["response"]["conversationMetadata"]["metadata"].is_object()
}

/// A successful CLI exit alone does not confirm which conversation accepted the notice.
pub(crate) fn send_confirmed(result: &[u8], to: Peer) -> bool {
    let Ok(obj) = json_response(result) else {
        return false;
    };
    let sent = &obj["response"]["sendMessage"];
    sent["recipientId"] == to.id.to_string()
        && (sent["error"].is_null() || sent["error"] == "")
        && [&obj, &obj["response"], sent].into_iter().all(|part| {
            ["accepted", "success"].iter().all(|field| {
                part.get(*field)
                    .is_none_or(|flag| flag.as_bool() == Some(true))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "ab123456-2345-4321-8456-123456789abc";
    const OTHER: &str = "cd654321-5432-4123-8234-123456789abc";
    fn encoded(v: Value) -> Vec<u8> {
        serde_json::to_vec(&v).unwrap()
    }
    #[test]
    fn records_new_id_once_after_validation_and_propagates_failure() {
        let p = Peer::new(Host::Agy, ID).unwrap();
        let valid = encoded(json!({"response":{"newConversation":{"conversationId":ID}}}));
        let mut ids = Vec::new();
        let peer = remember_created(&valid, |p| {
            ids.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(ids, [p]);
        assert_eq!(p, peer);
        let confused = encoded(
            json!({"response":{"conversationId":ID,"newConversation":{"conversationId":OTHER}}}),
        );
        assert!(remember_created(&confused, |_| panic!("unconfirmed ID")).is_err());
        assert!(remember_created(&valid, |_| bail!("write failed")).is_err());
        assert!(
            new_desktop(
                Path::new("."),
                "sample",
                "title",
                "hello",
                Duration::ZERO,
                |_| panic!("timeout")
            )
            .is_err()
        );
        assert!(verify_desktop(Path::new("."), p, "sample", Duration::ZERO).is_err());
        let before = Instant::now();
        let budget = deadline(Duration::from_secs(120)).unwrap();
        assert!(budget <= Instant::now() + Duration::from_secs(20));
        assert!(budget > before + Duration::from_secs(19));
    }

    #[test]
    fn new_desktop_picks_only_unambiguous_conversation_fields() {
        let expect = Peer::new(Host::Agy, ID).unwrap();
        for v in [
            json!({"response":{"newConversation":{"conversationId":ID,"projectId":OTHER}}}),
            json!({"response":{"newConversation":{"id":ID}}}),
            json!({"response":{"conversationId":ID}}),
            json!({"conversation_id":ID,"response":{"newConversation":ID}}),
            json!({"newConversation":{"conversation":{"id":ID}}}),
        ] {
            assert_eq!(created(&encoded(v)).unwrap(), expect)
        }
        for v in [
            json!({"conversationId":ID,"response":{"newConversation":{"conversationId":OTHER}}}),
            json!({"response":{"newConversation":{"projectId":ID,"note":"private_content"}}}),
            json!({"response":{"id":ID,"token":"private_content"}}),
            json!({"error":"private_content","response":{"conversationId":ID}}),
            json!({"response":{"newConversation":{"conversationId":"private_content"}}}),
        ] {
            let error = created(&encoded(v)).unwrap_err();
            assert!(!format!("{error:#}").contains("private_content"));
        }
    }
    #[test]
    fn metadata_rejects_other_sessions_and_requires_fallback_for_legacy() {
        let peer = Peer::new(Host::Agy, ID).unwrap();
        let validate = |m: Value| {
            metadata(
                &encoded(json!({"response":{"conversationMetadata":{"metadata":m}}})),
                peer,
            )
        };
        assert!(validate(json!({"conversationId":ID,"projectId":OTHER})).unwrap());
        assert!(validate(json!({"rootConversationId":ID})).unwrap());
        assert!(!validate(json!({"projectId":OTHER})).unwrap());
        assert!(validate(json!({"conversationId":OTHER})).is_err());
        assert!(validate(json!({"conversationId":ID,"id":OTHER})).is_err());
        assert!(validate(Value::Null).is_err());
        assert!(
            verify_desktop(
                Path::new("."),
                Peer::new(Host::Codex, ID).unwrap(),
                "sample",
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
    #[test]
    fn agentapi_queries_and_notifications_share_only_verified_target_context() {
        let target = Peer::new(Host::Agy, OTHER).unwrap();
        let inherited = [
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
            "AGY_CONVERSATION_ID",
            "ANTIGRAVITY_CONVERSATION_ID",
            "ANTIGRAVITY_SESSION_ID",
            "ANTIGRAVITY_AGENT_ID",
            "ANTIGRAVITY_PARENT_CONVERSATION_ID",
            "GEMINI_CONVERSATION_ID",
            "HIAI_MANAGED_SESSION",
            "HIAI_DESKTOP_CREATOR",
        ];
        for project in [None, Some("target-project")] {
            let mut hub = Command::new("never-launched");
            hub.arg("agentapi")
                .env("ANTIGRAVITY_LS_ADDRESS", "verified")
                .env("ANTIGRAVITY_CSRF_TOKEN", "verified")
                .env("ANTIGRAVITY_PROJECT_ID", "parent-project");
            for key in inherited {
                hub.env(key, ID);
            }
            scope_agentapi(&mut hub, project).unwrap();
            let query = metadata_query(&hub, target);
            assert!(query.get_args().last().is_some_and(|arg| arg == OTHER));
            for cmd in [&hub, &query] {
                for key in inherited {
                    assert!(
                        cmd.get_envs().any(|(k, v)| k == key && v.is_none()),
                        "{key}"
                    );
                }
                for key in ["ANTIGRAVITY_LS_ADDRESS", "ANTIGRAVITY_CSRF_TOKEN"] {
                    assert!(
                        cmd.get_envs()
                            .any(|(k, v)| k == key && v.is_some_and(|v| v == "verified"))
                    );
                }
                assert!(cmd.get_envs().any(|(k, v)| k == "ANTIGRAVITY_PROJECT_ID"
                    && v == project.map(std::ffi::OsStr::new)));
            }
        }
        assert!(scope_agentapi(&mut Command::new("never-launched"), Some("../invalid")).is_err());
    }
}

fn metadata_query(hub: &Command, to: Peer) -> Command {
    let mut query = Command::new(hub.get_program());
    query
        .arg("agentapi")
        .args(["get-conversation-metadata", &to.id.to_string()]);
    // Explicit removals must also be copied or the query inherits the sender.
    for (key, val) in hub.get_envs() {
        if let Some(v) = val {
            query.env(key, v);
        } else {
            query.env_remove(key);
        }
    }
    query
}

/// Discovery and metadata lookups are read-only. Only the returned command can send.
pub(crate) fn send_command(to: Peer, notice: &str, project_id: Option<&str>) -> Result<Command> {
    let hubs = local(project_id)?;
    let mut cmd = if hubs.len() == 1 {
        hubs.into_iter().next().unwrap()
    } else {
        let mut hits = Vec::new();
        for hub in hubs {
            let query = metadata_query(&hub, to);
            if let Ok(out) = crate::transport::run_child(query, "AgentAPI metadata")
                && confirmed_metadata(&out)
            {
                hits.push(hub)
            }
        }
        if hits.len() != 1 {
            bail!("多个桌面服务中没有唯一持有目标会话的实例")
        }
        hits.pop().unwrap()
    };
    cmd.args(["send-message", &to.id.to_string(), notice]);
    Ok(cmd)
}
