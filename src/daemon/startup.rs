//! Optional per-user logon registration. Reading status never creates a key.
#[cfg(windows)]
pub(crate) use registry::{set, status};

#[cfg(not(windows))]
pub(crate) fn status() -> anyhow::Result<bool> {
    Ok(false)
}

#[cfg(not(windows))]
pub(crate) fn set(_enable: bool) -> anyhow::Result<()> {
    anyhow::bail!("当前平台不支持 HIAI 登录自启")
}

#[cfg(any(windows, test))]
mod registration {
    use anyhow::{Context, Result, ensure};
    use std::path::Path;

    // The Run command line is limited to 260 UTF-16 units plus the REG_SZ NUL.
    pub(super) const MAX_BYTES: usize = (260 + 1) * 2;

    pub(super) fn command(exe: &Path) -> Result<Vec<u8>> {
        let path = exe.to_str().context("自启程序路径不是有效的 Unicode")?;
        ensure!(
            exe.is_absolute() && !path.contains('"') && !path.chars().any(char::is_control),
            "自启程序必须使用有效的绝对路径"
        );
        let bytes: Vec<_> = format!("\"{path}\" daemon start")
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        ensure!(
            bytes.len() <= MAX_BYTES,
            "登录自启命令超过 Windows 长度限制"
        );
        Ok(bytes)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Entry {
        Missing,
        Ours,
        Conflict,
    }

    impl Entry {
        pub(super) fn existing(is_string: bool, data: &[u8], expected: &[u8]) -> Self {
            // Compare the complete value including the terminator. Never accept
            // a prefix, an expandable string, or an earlier install path.
            if is_string && data == expected {
                Self::Ours
            } else {
                Self::Conflict
            }
        }

        pub(super) fn needs_change(self, enable: bool) -> Result<bool> {
            ensure!(
                self != Self::Conflict,
                "同名登录启动项属于其他命令，已保留原设置"
            );
            Ok(enable != (self == Self::Ours))
        }
    }
}

#[cfg(windows)]
mod registry {
    use super::registration::{Entry, MAX_BYTES, command};
    use anyhow::{Context, Result, ensure};
    use std::{
        env,
        ffi::OsString,
        io,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr,
    };
    use windows_sys::{
        Win32::{
            Foundation::{
                ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
                INVALID_HANDLE_VALUE,
            },
            Security::TOKEN_QUERY,
            Storage::FileSystem::{CommitTransaction, CreateTransaction},
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
                REG_SZ, RegCloseKey, RegCreateKeyTransactedW, RegDeleteValueW, RegOpenKeyExW,
                RegOpenKeyTransactedW, RegQueryValueExW, RegSetValueExW,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
            UI::Shell::GetUserProfileDirectoryW,
        },
        core::{PCWSTR, w},
    };

    const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const NAME: PCWSTR = w!("HIAI Daemon");

    // USERPROFILE selects HIAI state, but redirecting it for an isolated
    // project or test does not redirect HKCU. Never touch another profile's
    // login settings or arrange for a different daemon to start at logon.
    fn login_profile() -> Result<bool> {
        let Some(home) = env::var_os("USERPROFILE") else {
            return Ok(false);
        };
        let mut raw = ptr::null_mut();
        let mut buf = vec![0u16; 32768];
        let mut size = buf.len() as u32;
        // SAFETY: only query the caller's process token. The handle is owned
        // once and size is the output buffer capacity in UTF-16 units.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
                return Err(io::Error::last_os_error()).context("无法确认当前 Windows 用户");
            }
            let token = OwnedHandle::from_raw_handle(raw);
            if GetUserProfileDirectoryW(token.as_raw_handle(), buf.as_mut_ptr(), &mut size) == 0 {
                return Err(io::Error::last_os_error()).context("无法确认 Windows 登录目录");
            }
        }
        let end = buf
            .iter()
            .position(|&c| c == 0)
            .context("无效的 Windows 登录目录")?;
        let login = OsString::from_wide(&buf[..end]);
        Ok(home.eq_ignore_ascii_case(login.as_os_str()))
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: only successfully opened subkeys are wrapped in Key.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn check(code: u32) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    impl Key {
        fn entry(&self, expected: &[u8]) -> Result<Entry> {
            let mut data = [0u8; MAX_BYTES];
            let mut size = data.len() as u32;
            let mut kind = 0;
            // SAFETY: a live key, a fixed NUL-terminated name and a bounded
            // byte buffer. No string conversion or other Run entries are read.
            let code = unsafe {
                RegQueryValueExW(
                    self.0,
                    NAME,
                    ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut size,
                )
            };
            match code {
                ERROR_FILE_NOT_FOUND => Ok(Entry::Missing),
                ERROR_MORE_DATA => Ok(Entry::Conflict),
                ERROR_SUCCESS => Ok(Entry::existing(
                    kind == REG_SZ,
                    &data[..size as usize],
                    expected,
                )),
                _ => Err(io::Error::from_raw_os_error(code as i32))
                    .context("无法读取 HIAI 登录启动项"),
            }
        }
    }

    pub(crate) fn status() -> Result<bool> {
        if !login_profile()? {
            return Ok(false);
        }
        let mut raw = ptr::null_mut();
        // SAFETY: a predefined root and fixed subkey, opened read-only.
        let code = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_QUERY_VALUE, &mut raw) };
        if matches!(code, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(false);
        }
        check(code).context("无法查看当前用户的登录启动项")?;
        let key = Key(raw);
        Ok(key.entry(&command(&env::current_exe()?)?)? == Entry::Ours)
    }

    fn transaction() -> Result<OwnedHandle> {
        // SAFETY: default transaction options, no inherited handle or description.
        let raw =
            unsafe { CreateTransaction(ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0, ptr::null()) };
        if raw == INVALID_HANDLE_VALUE || raw.is_null() {
            return Err(io::Error::last_os_error()).context("无法创建登录启动项事务");
        }
        // SAFETY: exclusive ownership. Closing without a commit rolls back.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(crate) fn set(enable: bool) -> Result<()> {
        ensure!(
            login_profile()?,
            "当前用户目录与 Windows 登录目录不符，不能修改登录自启"
        );
        let expected = command(&env::current_exe()?)?;
        // Keep the ownership check and the single-value edit in one Windows
        // transaction. Never fall back to an unconditional write on contention.
        let tx = transaction()?;
        let mut raw = ptr::null_mut();
        let access = KEY_QUERY_VALUE | KEY_SET_VALUE;
        // SAFETY: fixed current-user path, live transaction, writable output
        // slot, default security. Disabling must not create a missing Run key.
        let code = unsafe {
            if enable {
                RegCreateKeyTransactedW(
                    HKEY_CURRENT_USER,
                    RUN,
                    0,
                    ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    access,
                    ptr::null(),
                    &mut raw,
                    ptr::null_mut(),
                    tx.as_raw_handle(),
                    ptr::null(),
                )
            } else {
                RegOpenKeyTransactedW(
                    HKEY_CURRENT_USER,
                    RUN,
                    0,
                    access,
                    &mut raw,
                    tx.as_raw_handle(),
                    ptr::null(),
                )
            }
        };
        if !enable && matches!(code, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(());
        }
        check(code).context("无法打开当前用户的登录启动项")?;
        let key = Key(raw);
        if !key.entry(&expected)?.needs_change(enable)? {
            return Ok(());
        }
        // SAFETY: only our fixed value is touched. The UTF-16LE buffer is
        // NUL-terminated, length-checked and alive through RegSetValueExW.
        let code = unsafe {
            if enable {
                RegSetValueExW(
                    key.0,
                    NAME,
                    0,
                    REG_SZ,
                    expected.as_ptr(),
                    expected.len() as u32,
                )
            } else {
                RegDeleteValueW(key.0, NAME)
            }
        };
        check(code).context("无法修改 HIAI 登录启动项")?;
        drop(key);
        // SAFETY: tx still owns the live transaction handle.
        if unsafe { CommitTransaction(tx.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error()).context("未能提交 HIAI 登录启动项修改");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::registration::{Entry, command};
    use anyhow::Result;
    use std::path::Path;

    #[cfg(windows)]
    const EXE: &str = r"C:\测试 目录 & 工具\hiai.exe";
    #[cfg(not(windows))]
    const EXE: &str = "/测试 目录 & 工具/hiai.exe";

    #[test]
    fn run_value_quotes_the_current_program_and_has_only_daemon_start() -> Result<()> {
        let bytes = command(Path::new(EXE))?;
        let (pairs, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty());
        let words: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        assert_eq!(
            String::from_utf16(&words)?,
            format!("\"{EXE}\" daemon start\0")
        );
        assert!(command(Path::new("hiai.exe")).is_err());
        assert!(command(Path::new(&format!("{EXE}\" --other"))).is_err());
        assert!(command(Path::new(&format!("{EXE}\0"))).is_err());
        assert!(command(Path::new(&format!("{EXE}{}", "🚀".repeat(125)))).is_err());
        Ok(())
    }

    #[test]
    fn exact_registration_is_reversible_and_repeat_requests_are_no_ops() -> Result<()> {
        let expected = command(Path::new(EXE))?;
        let current = Entry::existing(true, &expected, &expected);
        assert_eq!(current, Entry::Ours);
        assert!(Entry::Missing.needs_change(true)?);
        assert!(!current.needs_change(true)?);
        assert!(current.needs_change(false)?);
        assert!(!Entry::Missing.needs_change(false)?);
        Ok(())
    }

    #[test]
    fn neither_enable_nor_disable_can_replace_a_conflicting_value() -> Result<()> {
        let expected = command(Path::new(EXE))?;
        let other = command(&Path::new(EXE).with_file_name("other.exe"))?;
        let mut extra = expected[..expected.len() - 2].to_vec();
        extra.extend(" --other\0".encode_utf16().flat_map(u16::to_le_bytes));
        let mut trailing = expected.clone();
        trailing.extend([0, 0]);
        for entry in [
            Entry::existing(false, &expected, &expected),
            Entry::existing(true, &other, &expected),
            Entry::existing(true, &extra, &expected),
            Entry::existing(true, &trailing, &expected),
            Entry::existing(true, &expected[..expected.len() - 2], &expected),
            Entry::existing(true, &[], &expected),
        ] {
            assert_eq!(entry, Entry::Conflict);
            assert!(entry.needs_change(true).is_err());
            assert!(entry.needs_change(false).is_err());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_does_not_install_a_fallback() {
        assert!(!super::status().unwrap());
        assert!(super::set(true).is_err());
        assert!(super::set(false).is_err());
    }
}
