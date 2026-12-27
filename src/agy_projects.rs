//! The CLI and Desktop use separate conversation stores. Work only with
//! the verified Desktop hub, never the global CLI's default project.
use crate::{
    desktop_project::{self as projects, Project},
    identity::Peer,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
enum Op {
    List,
    Read,
    Create,
}
impl Op {
    fn method(self) -> &'static str {
        match self {
            Self::List => "ListProjects",
            Self::Read => "ReadProject",
            Self::Create => "CreateProject",
        }
    }
}

#[cfg(windows)]
mod local {
    use super::*;
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Handle {
        fn new(handle: *mut c_void) -> Result<Self> {
            ensure!(!handle.is_null(), "AGY 本机项目服务连接失败");
            Ok(Self(handle))
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: non-null owned WinHTTP handle, closed once.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    pub(super) fn call(op: Op, body: &Value, deadline: Instant) -> Result<Value> {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(4000) as i32;
        ensure!(ms > 0, "AGY 桌面项目请求超时");
        let (port, token) = crate::agy::project_channel()?;
        let verb = wide("POST");
        let target = wide(&format!(
            "/exa.language_server_pb.LanguageServerService/{}",
            op.method()
        ));
        let server = wide("127.0.0.1");
        let agent = wide("HIAI");
        let payload = serde_json::to_vec(body)?;
        ensure!(payload.len() <= 128 * 1024, "AGY 项目参数过长");
        let headers = wide(&format!(
            "Content-Type: application/json\r\nConnect-Protocol-Version: 1\r\nX-Codeium-Csrf-Token: {token}\r\n"
        ));
        // SAFETY: every pointer is a live buffer of the length passed here.
        // Synchronous handles are dropped in reverse order. No proxies, ambient
        // auth, redirection, cookies, or credential-bearing logs are permitted.
        unsafe {
            let session = Handle::new(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            ensure!(
                WinHttpSetTimeouts(session.0, ms, ms, ms, ms) != 0,
                "无法设置 AGY 超时"
            );
            let connection = Handle::new(WinHttpConnect(session.0, server.as_ptr(), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                null(),
                0,
            ))?;
            let restrictions: u32 = WINHTTP_DISABLE_AUTHENTICATION
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_REDIRECTS;
            ensure!(
                WinHttpSetOption(
                    request.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&restrictions as *const u32).cast(),
                    4
                ) != 0,
                "无法限定本机项目请求"
            );
            ensure!(Instant::now() < deadline, "等待 AGY 项目服务超时");
            ensure!(
                WinHttpSendRequest(
                    request.0,
                    headers.as_ptr(),
                    (headers.len() - 1) as u32,
                    payload.as_ptr().cast(),
                    payload.len() as u32,
                    payload.len() as u32,
                    0
                ) != 0,
                "AGY {} 请求未完成，未自动重发",
                op.method()
            );
            ensure!(
                WinHttpReceiveResponse(request.0, null_mut()) != 0,
                "AGY {} 未返回响应",
                op.method()
            );
            let mut status = 0u32;
            let mut size = 4u32;
            ensure!(
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&mut status as *mut u32).cast(),
                    &mut size,
                    null_mut()
                ) != 0,
                "无法核验 AGY 响应"
            );
            ensure!(
                status == 200,
                "AGY {} 拒绝请求 (HTTP {status})",
                op.method()
            );
            let mut buf = [0u8; 8192];
            let mut data = Vec::new();
            loop {
                let mut read = 0u32;
                ensure!(Instant::now() < deadline, "AGY 项目响应超时");
                ensure!(
                    WinHttpReadData(
                        request.0,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &mut read
                    ) != 0,
                    "AGY 项目响应中断"
                );
                if read == 0 {
                    break;
                }
                ensure!(
                    data.len() + read as usize <= 4 * 1024 * 1024,
                    "AGY 项目响应过大"
                );
                data.extend_from_slice(&buf[..read as usize]);
            }
            let value: Value =
                serde_json::from_slice(&data).context("AGY 项目响应不是有效 JSON")?;
            ensure!(
                value.is_object() && value["error"].is_null() && value["code"].is_null(),
                "AGY 项目响应异常"
            );
            Ok(value)
        }
    }
}

#[cfg(not(windows))]
mod local {
    use super::*;
    pub(super) fn call(op: Op, _: &Value, _: Instant) -> Result<Value> {
        anyhow::bail!("AGY 桌面项目仅支持 Windows，未调用 {}", op.method())
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn deadline(timeout: Duration) -> Result<Instant> {
    ensure!(!timeout.is_zero(), "AGY 项目请求超时");
    Ok(Instant::now() + timeout.min(Duration::from_secs(20)))
}

fn folder_uri(root: &Path) -> Result<String> {
    use std::fmt::Write;
    let mut path = projects::display(root)?.replace('\\', "/");
    let mut uri = String::from("file://");
    if path.as_bytes().get(1) == Some(&b':') {
        path[..1].make_ascii_lowercase();
        uri.push('/');
    }
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(byte as char)
        } else {
            write!(uri, "%{byte:02X}")?;
        }
    }
    Ok(uri)
}

fn folder_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file:///")?;
    if path.is_empty() || path.starts_with('/') || path.contains(['\\', '?', '#']) {
        return None;
    }
    let mut raw = Vec::new();
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let b = (char::from(bytes.next()?).to_digit(16)? * 16
                + char::from(bytes.next()?).to_digit(16)?) as u8;
            if matches!(b, b'/' | b'\\' | 0) {
                return None;
            }
            raw.push(b)
        } else {
            raw.push(byte)
        }
    }
    let decoded = String::from_utf8(raw).ok()?;
    if !matches!(decoded.as_bytes(),[b,b':',b'/',..] if b.is_ascii_alphabetic()) {
        return None;
    }
    let path = PathBuf::from(decoded);
    projects::display(&path).ok().map(PathBuf::from)
}

fn row(p: &Value) -> Result<Project> {
    let id = p["id"].as_str().context("AGY 项目缺少编号")?;
    let name = p["name"].as_str().unwrap_or_default().to_owned();
    let mut roots = Vec::new();
    if let Some(items) = p["projectResources"].get("resources") {
        for resource in items.as_array().context("AGY 项目目录格式异常")? {
            // Preserve a non-local / unrecognised resource as an invalid
            // extra root. It must never turn a multi-root match into a hit.
            roots.push(
                resource["folderUri"]
                    .as_str()
                    .and_then(folder_path)
                    .unwrap_or_default(),
            );
        }
    }
    Ok(Project {
        id: id.to_owned(),
        name,
        roots,
    })
}

fn read(id: &str, end: Instant) -> Result<Value> {
    ensure!(valid_id(id), "AGY 桌面项目编号无效");
    let mut reply = local::call(Op::Read, &json!({"id":id}), end)?;
    let project = reply["project"].take();
    ensure!(project["id"] == id, "AGY 返回了其他项目，未继续");
    Ok(project)
}

fn lookup(root: &Path, name: &str, end: Instant) -> Result<Option<String>> {
    let response = local::call(Op::List, &json!({"backend":"BACKEND_TYPE_LOCAL"}), end)?;
    check_list(&response)?;
    let mut rows = Vec::new();
    if let Some(ids) = response.get("projectIds") {
        for id in ids.as_array().context("AGY 项目列表格式错误")? {
            let p = read(id.as_str().context("AGY 项目编号无效")?, end)?;
            let parsed = row(&p)?;
            if p["archived"] == true
                && (parsed.name == name
                    || parsed.roots.iter().any(|v| projects::matches_root(root, v)))
            {
                anyhow::bail!("AGY 中有同名或同目录的归档项目，请先检查")
            }
            rows.push(parsed)
        }
    } else {
        ensure!(
            response.as_object().is_some_and(|v| v.is_empty()),
            "无法核对 AGY 桌面项目列表"
        );
    }
    projects::select(root, name, &rows)
}

fn check_list(response: &Value) -> Result<()> {
    // Current local ListProjects has no pagination. Never assume that an
    // unfamiliar or incomplete reply proves that the workspace is absent.
    ensure!(
        response
            .as_object()
            .is_some_and(|o| o.keys().all(|s| s == "projectIds")),
        "AGY 项目列表不完整或接口版本不匹配，未新建项目"
    );
    if let Some(ids) = response.get("projectIds") {
        let ids = ids.as_array().context("AGY 项目列表不是数组")?;
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            let key = id.as_str().context("AGY 项目编号格式异常")?;
            ensure!(
                valid_id(key) && seen.insert(key),
                "AGY 项目列表存在无效或重复编号"
            );
        }
    }
    Ok(())
}

fn validate(root: &Path, id: &str, project: &Value) -> Result<()> {
    ensure!(
        project["archived"] != true && project["sidecar"].is_null(),
        "AGY 项目已归档或归其他服务管理"
    );
    let name = projects::name(root)?;
    let verified = projects::select(root, &name, &[row(project)?])?;
    ensure!(
        verified.as_deref() == Some(id),
        "AGY 项目归属与当前工作区不符"
    );
    Ok(())
}

pub fn ensure_project(db: &crate::store::Store, name: &str, timeout: Duration) -> Result<String> {
    let root = &db.root;
    ensure!(cfg!(windows), "AGY 本机项目接口仅支持 Windows");
    ensure!(projects::name(root)? == name, "AGY 项目名与当前目录不一致");
    let end = deadline(timeout)?;
    if let Some(id) = lookup(root, name, end)? {
        validate(root, &id, &read(&id, end)?)?;
        db.conn.execute(
            "DELETE FROM hiai_desktop_project_requests WHERE host='agy' AND name=? AND root=?",
            rusqlite::params![name, projects::display(root)?],
        )?;
        return Ok(id);
    }
    let proposed = reserve_project(db, name)?;
    let request = json!({"backend":"BACKEND_TYPE_LOCAL","project":{"id":proposed,"name":name,
        "projectResources":{"resources":[{"folderUri":folder_uri(root)?}]}}});
    let receipt = local::call(Op::Create, &request, end)?;
    // The installed API returns an empty CreateProjectResponse. A new
    // version may return a project; it must agree with the following read.
    if let Some(id) = receipt
        .get("projectId")
        .or_else(|| receipt["project"].get("id"))
    {
        ensure!(
            id.as_str() == Some(&proposed),
            "AGY 返回意外的项目 ID，未启动会话"
        );
    }
    let id =
        lookup(root, name, end)?.context("AGY 创建后尚不能确认项目，请检查桌面端，未启动会话")?;
    validate(root, &id, &read(&id, end)?)?;
    ensure!(id == proposed, "AGY 回读项目与本次创建请求不一致，已停止");
    db.conn.execute(
        "DELETE FROM hiai_desktop_project_requests WHERE host='agy' AND proposed_id=?",
        [&id],
    )?;
    Ok(id)
}

fn reserve_project(db: &crate::store::Store, name: &str) -> Result<String> {
    let proposed = Uuid::new_v4().to_string();
    let n=db.conn.execute("INSERT OR IGNORE INTO hiai_desktop_project_requests(host,proposed_id,name,root) VALUES('agy',?,?,?)",
        rusqlite::params![proposed,name,projects::display(&db.root)?])?;
    ensure!(
        n == 1,
        "上次 AGY 建项目的结果尚不确定，未重复提交。请在 AGY 确认或手动建立同名、同目录项目，再启动团队。"
    );
    Ok(proposed)
}
pub fn verify_project(root: &Path, id: &str, timeout: Duration) -> Result<()> {
    let end = deadline(timeout)?;
    validate(root, id, &read(id, end)?)
}

fn contains_conversation(project: &Value, peer: Peer) -> bool {
    project["projectConversations"]["conversations"]
        .as_array()
        .is_some_and(|rows| {
            rows.iter()
                .any(|r| r["conversationId"] == peer.id.to_string())
        })
}

pub fn verify_membership(
    root: &Path,
    id: &str,
    peer: Peer,
    metadata_match: bool,
    timeout: Duration,
) -> Result<()> {
    let project = read(id, deadline(timeout)?)?;
    validate(root, id, &project)?;
    ensure!(
        metadata_match || contains_conversation(&project, peer),
        "无法确认 AGY 对话归属。请查看桌面端后用原会话重试，未重复创建"
    );
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires an active local AGY desktop"]
fn local_project_schema_only() -> Result<()> {
    let end = deadline(Duration::from_secs(12))?;
    let result = local::call(Op::List, &json!({"backend":"BACKEND_TYPE_LOCAL"}), end)?;
    let ids = result["projectIds"]
        .as_array()
        .context("missing projectIds")?;
    println!("project IDs available = {}", ids.len());
    if let Some(id) = ids
        .iter()
        .find_map(|v| v.as_str().filter(|s| Uuid::parse_str(s).is_ok()))
    {
        let project = read(id, end)?;
        let fields = row(&project)?;
        println!(
            "AGY typed read: id matched={}, has name={}, root count={}, supported={}",
            fields.id == id,
            !fields.name.is_empty(),
            fields.roots.len(),
            fields.roots.iter().all(|r| r.is_absolute())
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_local_paths_and_reject_ambiguous_uris() {
        let root = Path::new(r"\\?\E:\试用\HIAI 项目 #42 + 90%");
        let uri = folder_uri(root).unwrap();
        assert!(uri.starts_with("file:///e%3A/"));
        assert!(uri.contains("%20") && uri.contains("%23") && uri.contains("%25"));
        assert!(projects::matches_root(root, &folder_path(&uri).unwrap()));
        for invalid in [
            "file://host/data",
            "http://example.test/d",
            "file:///E:/abc?test",
            "file:///e%3A/dir%2fother",
            "file:///E:/x/%2e%2e/y",
            "file:///E:/a%00b",
            "file:///E:/a%5cb",
            "file:///E:/x%GG",
        ] {
            assert!(folder_path(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn no_create_after_an_incomplete_registry_or_conflicting_project() {
        let root = Path::new(r"E:\test\新建项目");
        let data = json!({"name":"新建项目","id":"local1","projectResources":{"resources":[{"folderUri":folder_uri(root).unwrap()}]}});
        validate(root, "local1", &data).unwrap();
        assert!(validate(root, "wrong-id", &data).is_err());
        for k in ["archived", "sidecar"] {
            let mut item = data.clone();
            item[k] = json!(true);
            assert!(validate(root, "local1", &item).is_err());
        }
        let mut multi = data.clone();
        multi["projectResources"]["resources"]
            .as_array_mut()
            .unwrap()
            .push(json!({"remoteResource":{"id":"abc"}}));
        assert!(validate(root, "local1", &multi).is_err());
        assert!(check_list(&json!({"projectIds":["ok","default-cli-project"]})).is_ok());
        for invalid in [
            json!({"projectIds":["same","same"]}),
            json!({"projectIds":["p"],"nextCursor":"more"}),
            json!({"projectIds":["../untrusted"]}),
            json!({"projectIds":null}),
            json!({"unexpected":"missing"}),
        ] {
            assert!(check_list(&invalid).is_err());
        }
    }

    #[test]
    fn uncertain_project_create_reserves_one_attempt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = crate::store::Store::open(dir.path())?;
        crate::team::bootstrap(&db)?;
        let name = projects::name(&db.root)?;
        let first = reserve_project(&db, &name)?;
        assert!(reserve_project(&db, &name).is_err());
        let current: String = db.conn.query_row(
            "SELECT proposed_id FROM hiai_desktop_project_requests WHERE host='agy'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(current, first);
        Ok(())
    }

    #[test]
    fn project_conversation_confirmation_is_exact() {
        let peer = Peer {
            host: crate::identity::Host::Agy,
            id: Uuid::new_v4(),
        };
        let data = json!({"projectConversations":{"conversations":[{"conversationId":peer.id.to_string()}]}});
        assert!(contains_conversation(&data, peer));
        assert!(!contains_conversation(
            &data,
            Peer {
                host: peer.host,
                id: Uuid::new_v4()
            }
        ));
        assert!(!contains_conversation(&json!({}), peer));
    }
}
