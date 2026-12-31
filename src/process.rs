//! A single process invocation with a bounded lifetime. No shell expansion.
use crate::identity::Host;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::File,
    io::{Read, Seek, Write},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

pub fn isolate(cmd: &mut Command) {
    for name in [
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
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(name);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
}

pub fn program(name: &str) -> Result<Command> {
    let file = format!("{}{}", name, env::consts::EXE_SUFFIX);
    let search = env::var_os("PATH").unwrap_or_default();
    let packaged = if name == "codex" {
        env::var_os("CODEX_APP_RUNTIME_CLI_PATH").map(PathBuf::from)
    } else {
        None
    };
    let path = packaged
        .into_iter()
        .chain(
            env::split_paths(&search)
                .filter(|p| p.is_absolute())
                .map(|d| d.join(&file)),
        )
        .find(|p| p.is_absolute() && p.file_name() == Some(file.as_ref()) && p.is_file());
    #[cfg(windows)]
    let path = path.or_else(|| {
        if name == "codex" {
            desktop_binary()
        } else {
            None
        }
    });
    let path = path.with_context(|| format!("找不到 {file}，请在 PATH 中配置本机程序"))?;
    let mut cmd = Command::new(path);
    isolate(&mut cmd);
    Ok(cmd)
}
// A shell opened by Explorer often lacks the Desktop app's process-only PATH.
// Resolve its registered package before any request, never after a failed dispatch.
#[cfg(windows)]
fn desktop_binary() -> Option<PathBuf> {
    let ps = PathBuf::from(env::var_os("SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut query = Command::new(ps);
    isolate(&mut query);
    query.args([
        "-NoProfile",
        "-NoLogo",
        "-NonInteractive",
        "-Command",
        "(Get-AppxPackage -Name OpenAI.Codex | Select-Object -First 1).PackageFullName",
    ]);
    let result = invoke(query, &[], 10).ok()?;
    let package = std::str::from_utf8(&result.stdout).ok()?.trim();
    if !result.status.success()
        || !package.starts_with("OpenAI.Codex_")
        || !package.ends_with("__2p2nqsd0c76g0")
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    let path = PathBuf::from(env::var_os("ProgramFiles")?)
        .join("WindowsApps")
        .join(package)
        .join("app/resources/codex.exe");
    path.is_file().then_some(path)
}

#[cfg(all(windows, test))]
#[test]
#[ignore = "requires a local Codex Desktop installation"]
fn installed_desktop_cli_is_available_to_the_workbench() -> Result<()> {
    let path = desktop_binary().context("无法定位 Codex 桌面程序")?;
    let mut cmd = Command::new(path);
    isolate(&mut cmd);
    cmd.arg("--version");
    let out = invoke(cmd, &[], 10)?;
    ensure!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("codex"),
        "无法启动 Codex CLI"
    );
    Ok(())
}
pub fn cli(host: Host) -> Result<Command> {
    program(host.as_str())
}

#[cfg(windows)]
fn group(child: &Child) -> Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: the job handle is owned exactly once, the child handle is borrowed,
    // and the information structure remains valid until SetInformation returns.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(job)
    }
}
fn read(mut file: File, cap: u64) -> Result<Vec<u8>> {
    file.rewind()?;
    let mut v = Vec::new();
    file.take(cap + 1).read_to_end(&mut v)?;
    ensure!(v.len() as u64 <= cap, "进程输出过大");
    Ok(v)
}
pub fn invoke(mut cmd: Command, input: &[u8], timeout: u64) -> Result<Output> {
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(input)?;
    stdin.rewind()?;
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    cmd.stdin(Stdio::from(stdin))
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().context("无法启动本机程序")?;
    #[cfg(windows)]
    let job = match group(&child) {
        Ok(job) => Some(job),
        Err(_) if child.try_wait()?.is_some() => None,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.context("无法约束工作进程的生命周期"));
        }
    };
    let status = child.wait_timeout(Duration::from_secs(timeout));
    #[cfg(windows)]
    drop(job);
    let status = match status {
        Ok(Some(s)) => s,
        other => {
            #[cfg(unix)]
            {
                // The process group was created specifically for this invocation.
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &format!("-{}", child.id())])
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
            other?;
            bail!("超过 {timeout} 秒，已终止本次调用")
        }
    };
    Ok(Output {
        status,
        stdout: read(stdout, 32 * 1024 * 1024)?,
        stderr: read(stderr, 2 * 1024 * 1024)?,
    })
}
