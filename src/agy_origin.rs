//! Verify an AGY desktop tool call without inspecting another process's
//! environment, command line or memory. Do not walk through another harness.
#[cfg(windows)]
pub(crate) fn desktop_tool() -> bool {
    windows::installed().is_some_and(|(_, bin)| {
        windows::check(&bin.join("language_server.exe"), Some(&bin)).unwrap_or(false)
    })
}

#[cfg(windows)]
pub(crate) fn desktop_paths() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    windows::installed()
}

// In unit tests the parent is another instance of the Rust test runner. No
// environment switch or replacement install path exists in the shipped CLI.
#[cfg(all(windows, test))]
pub(crate) fn test_parent() -> bool {
    windows::check(&std::env::current_exe().unwrap(), None).unwrap_or(false)
}

#[cfg(not(windows))]
pub(crate) fn desktop_tool() -> bool {
    false
}

#[cfg(windows)]
mod windows {
    use std::{
        collections::HashMap,
        ffi::OsString,
        io,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::{Path, PathBuf},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE},
        Security::TOKEN_QUERY,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::Shell::{
            CSIDL_PROGRAM_FILES, CSIDL_PROGRAM_FILESX86, CSIDL_SYSTEM, CSIDL_SYSTEMX86,
            GetUserProfileDirectoryW, SHGetFolderPathW,
        },
    };

    // A caller may be running with a redirected USERPROFILE or LOCALAPPDATA.
    // Resolve the profile belonging to this process's Windows token instead.
    pub(super) fn installed() -> Option<(PathBuf, PathBuf)> {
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

    fn folder(id: u32) -> Option<PathBuf> {
        let mut buf = [0u16; 260];
        // SAFETY: the Shell API requires a writable MAX_PATH buffer.
        if unsafe {
            SHGetFolderPathW(
                std::ptr::null_mut(),
                id as i32,
                std::ptr::null_mut(),
                0,
                buf.as_mut_ptr(),
            )
        } != 0
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0)?;
        PathBuf::from(OsString::from_wide(&buf[..end]))
            .canonicalize()
            .ok()
    }

    fn same(a: &Path, b: &Path) -> bool {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    }

    fn bridge(exe: &Path, bin: Option<&Path>) -> bool {
        // Desktop builds may put their helper or an Electron subprocess
        // below the language server. Neither is itself an identity anchor.
        if bin.is_some_and(|p| {
            same(exe, &p.join("agy-desktop-helper.exe"))
                || p.parent()
                    .and_then(Path::parent)
                    .is_some_and(|app| same(exe, &app.join("Antigravity.exe")))
        }) {
            return true;
        }
        for base in [CSIDL_SYSTEM, CSIDL_SYSTEMX86]
            .into_iter()
            .filter_map(folder)
        {
            if [
                "cmd.exe",
                "conhost.exe",
                "OpenConsole.exe",
                r"WindowsPowerShell\v1.0\powershell.exe",
            ]
            .iter()
            .any(|f| same(exe, &base.join(f)))
            {
                return true;
            }
        }
        for base in [CSIDL_PROGRAM_FILES, CSIDL_PROGRAM_FILESX86]
            .into_iter()
            .filter_map(folder)
        {
            if same(exe, &base.join(r"PowerShell\7\pwsh.exe")) {
                return true;
            }
            let Some(pkg) = exe.parent() else { continue };
            if !pkg
                .parent()
                .is_some_and(|p| same(p, &base.join("WindowsApps")))
            {
                continue;
            }
            let name = pkg
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.ends_with("__8wekyb3d8bbwe")
                && ((name.starts_with("microsoft.windowsterminal_")
                    && same(exe, &pkg.join("OpenConsole.exe")))
                    || (name.starts_with("microsoft.powershell_")
                        && same(exe, &pkg.join("pwsh.exe"))))
            {
                return true;
            }
        }
        false
    }

    #[test]
    fn command_bridges_need_the_right_directory() {
        let system = folder(CSIDL_SYSTEM).unwrap();
        assert!(bridge(&system.join("cmd.exe"), None));
        assert!(bridge(&system.join("conhost.exe"), None));
        assert!(bridge(
            &system.join(r"WindowsPowerShell\v1.0\powershell.exe"),
            None
        ));
        let bin = Path::new(r"C:\example\app\resources\bin");
        assert!(bridge(
            Path::new(r"C:\example\app\Antigravity.exe"),
            Some(bin)
        ));
        for name in [
            "cmd.exe",
            "pwsh.exe",
            "conhost.exe",
            "Antigravity.exe",
            "codex.exe",
            "language_server.exe",
        ] {
            assert!(!bridge(&Path::new(r"C:\unrelated").join(name), Some(bin)));
        }
    }

    // Keep only numeric links. Names from the snapshot alone never authenticate
    // a caller. Query image paths only for the immediate chain of this command.
    fn parents() -> io::Result<HashMap<u32, u32>> {
        // SAFETY: a valid snapshot has a single owner until enumeration ends.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE || raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut links = HashMap::new();
        // SAFETY: entry has the required size and remains live for each call.
        if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            return Err(io::Error::last_os_error());
        }
        loop {
            links.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok(links);
                }
                return Err(e);
            }
        }
    }

    fn image(pid: u32) -> io::Result<(PathBuf, u64)> {
        // SAFETY: use one non-inheritable handle for both properties of the same
        // process. No VM_READ access. The image buffer is sized in UTF-16 units.
        unsafe {
            let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            let mut path = vec![0u16; 32768];
            let mut len = path.len() as u32;
            let mut created = FILETIME::default();
            let mut ended = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if QueryFullProcessImageNameW(handle.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
                == 0
                || GetProcessTimes(
                    handle.as_raw_handle(),
                    &mut created,
                    &mut ended,
                    &mut kernel,
                    &mut user,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let birth = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
            Ok((OsString::from_wide(&path[..len as usize]).into(), birth))
        }
    }

    pub(super) fn check(server: &Path, bin: Option<&Path>) -> io::Result<bool> {
        let server = server.canonicalize()?;
        let links = parents()?;
        let mut pid = std::process::id();
        let (_, mut child_time) = image(pid)?;
        for _ in 0..8 {
            let Some(&parent) = links.get(&pid) else {
                return Ok(false);
            };
            if parent == 0 || parent == pid {
                return Ok(false);
            }
            let (exe, created) = image(parent)?;
            // A recycled PID cannot be the parent of an older process.
            if created > child_time {
                return Ok(false);
            }
            let exe = exe.canonicalize()?;
            if same(&exe, &server) {
                return Ok(true);
            }
            if !bridge(&exe, bin) {
                return Ok(false);
            }
            pid = parent;
            child_time = created;
        }
        Ok(false)
    }
}
