//! One verified Windows desktop endpoint. No fallback to a CLI conversation.
use crate::identity::Peer;
use anyhow::{Result, ensure};
use std::process::Command;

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
    pub(super) fn local() -> Result<Command> {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").context("找不到 USERPROFILE")?);
        let (profile, bin) = installed().context("未找到当前 Windows 账户下的 AGY 桌面版")?;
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
        let mut hubs = hubs;
        let host = hubs.next().context("未找到已校验的 AGY 桌面服务")?;
        ensure!(
            hubs.next().is_none(),
            "存在多个 AGY 桌面服务，无法唯一确定收件端"
        );
        let mut c = Command::new(&exe);
        crate::process::isolate(&mut c);
        c.arg("agentapi")
            .env(
                "ANTIGRAVITY_LS_ADDRESS",
                format!("http://127.0.0.1:{}", host.http_port),
            )
            .env("ANTIGRAVITY_CSRF_TOKEN", host.csrf_token)
            .env("NO_PROXY", "127.0.0.1,localhost");
        Ok(c)
    }
    fn installed() -> Option<(PathBuf, PathBuf)> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Security::TOKEN_QUERY,
            System::Threading::{GetCurrentProcess, OpenProcessToken},
            UI::Shell::GetUserProfileDirectoryW,
        };
        let mut buf = vec![0u16; 32768];
        let mut size = buf.len() as u32;
        let mut raw = std::ptr::null_mut();
        // SAFETY: request only TOKEN_QUERY on our own process. The returned
        // handle is owned once, and size is the buffer capacity in wide chars.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(raw);
            if GetUserProfileDirectoryW(token.as_raw_handle(), buf.as_mut_ptr(), &mut size) == 0 {
                return None;
            }
        }
        let end = buf.iter().position(|&c| c == 0)?;
        let profile = PathBuf::from(OsString::from_wide(&buf[..end]));
        let bin = crate::routing::local_root(&profile.join(crate::agy::DESKTOP_BIN))?;
        let server = bin.join("language_server.exe");
        server
            .symlink_metadata()
            .ok()?
            .is_file()
            .then_some((profile, bin))
    }
}
#[cfg(windows)]
pub fn command(to: Peer, text: &str) -> Result<Command> {
    let mut cmd = windows::local()?;
    cmd.args(["send-message", &to.id.to_string(), text]);
    Ok(cmd)
}
#[cfg(not(windows))]
pub fn command(_: Peer, _: &str) -> Result<Command> {
    anyhow::bail!("AGY 原会话消息仅支持 Windows")
}
use serde_json::Value;
fn json_response(bytes: &[u8]) -> Result<Value> {
    let v: Value =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("AgentAPI 未返回有效 JSON"))?;
    for obj in [&v, &v["response"], &v["response"]["sendMessage"]] {
        ensure!(
            obj["error"].is_null() || obj["error"] == "",
            "AgentAPI 返回错误，未重试"
        );
    }
    ensure!(v.is_object(), "AgentAPI 返回格式不符");
    Ok(v)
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
