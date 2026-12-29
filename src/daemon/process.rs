//! Both the supervisor and its child run as the caller, outside any project.
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[cfg(windows)]
fn creation_flags(detached: bool) -> u32 {
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
    // A new group separates the supervisor from console control events. Keep
    // the caller's job restrictions. DETACHED_PROCESS would cancel NO_WINDOW.
    CREATE_NO_WINDOW
        | if detached {
            CREATE_NEW_PROCESS_GROUP
        } else {
            0
        }
}

fn configure(cmd: &mut Command, home: Option<&Path>, args: &[&str], detached: bool) -> Result<()> {
    let exe = Path::new(cmd.get_program());
    ensure!(
        exe.is_absolute(),
        "后台程序必须使用当前可执行文件的绝对路径"
    );
    let dir = home
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| exe.parent())
        .context("无法确定后台工作目录")?
        .to_owned();
    // This also clears HIAI worker markers. Keep profile paths, host
    // installation paths and the caller's sandbox environment intact.
    crate::transport::isolate_codex(cmd);
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(creation_flags(detached));
    }
    #[cfg(unix)]
    if detached {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(any(windows, unix)))]
    let _ = detached;
    Ok(())
}

pub(crate) fn spawn(args: &[&str], detached: bool) -> Result<Child> {
    let mut cmd = Command::new(env::current_exe().context("无法定位当前 HIAI 程序")?);
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    configure(&mut cmd, home.as_deref(), args, detached)?;
    #[cfg(windows)]
    crate::transport::private_stdio_pipes()?;
    cmd.spawn().context("无法启动 HIAI 后台进程")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn daemon_command_keeps_paths_and_drops_caller_identities() -> Result<()> {
        let home = tempfile::tempdir()?;
        let exe = home.path().join("程序 目录").join("hiai.exe");
        let args = ["daemon", "worker", "ab123456-2345-4321-8456-123456789abc"];
        let cleared = [
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
            "CODEX_TOOL_CALL_ID",
            "CODEX_MCP_PARENT_BINDING",
            "CODEX_MCP_PARENT_PID",
            "CODEX_APP_TOOLS_PIPE_PATH",
            "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
            "AGY_CONVERSATION_ID",
            "ANTIGRAVITY_CONVERSATION_ID",
            "ANTIGRAVITY_SESSION_ID",
            "ANTIGRAVITY_AGENT_ID",
            "ANTIGRAVITY_PARENT_CONVERSATION_ID",
            "GEMINI_CONVERSATION_ID",
            "ANTIGRAVITY_LS_ADDRESS",
            "ANTIGRAVITY_CSRF_TOKEN",
            "ANTIGRAVITY_PROJECT_ID",
            "HIAI_MANAGED_SESSION",
            "HIAI_DESKTOP_CREATOR",
            "HIAI_CODEX_WAKE_ID",
        ];
        let preserved = [
            "USERPROFILE",
            "HOME",
            "CODEX_HOME",
            "CODEX_APP_RUNTIME_CLI_PATH",
            "HIAI_TEST_SANDBOX",
        ];
        for detached in [false, true] {
            let mut cmd = Command::new(&exe);
            for name in cleared.into_iter().chain(preserved) {
                cmd.env(name, "fixture");
            }
            configure(&mut cmd, Some(home.path()), &args, detached)?;
            assert_eq!(cmd.get_program(), exe.as_os_str());
            assert_eq!(cmd.get_current_dir(), Some(home.path()));
            assert!(cmd.get_args().eq(args.map(OsStr::new)));
            for name in cleared {
                assert!(
                    cmd.get_envs().any(|(k, v)| k == name && v.is_none()),
                    "{name}"
                );
            }
            for name in preserved {
                assert!(
                    cmd.get_envs()
                        .any(|(k, v)| k == name && v == Some(OsStr::new("fixture"))),
                    "{name}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn missing_home_uses_executable_directory_and_never_searches_path() -> Result<()> {
        let bin = tempfile::tempdir()?;
        let mut cmd = Command::new(bin.path().join("hiai.exe"));
        configure(
            &mut cmd,
            Some(Path::new("relative")),
            &["daemon", "start"],
            true,
        )?;
        assert_eq!(cmd.get_current_dir(), Some(bin.path()));
        assert!(configure(&mut Command::new("hiai"), None, &[], false).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn only_the_supervisor_gets_a_new_group() {
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        assert_eq!(creation_flags(false), CREATE_NO_WINDOW);
        assert_eq!(
            creation_flags(true),
            CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        );
    }
}
