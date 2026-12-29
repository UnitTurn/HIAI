//! Keep implicit CLI discovery under a disposable project boundary, even
//! when TEMP or CARGO_TARGET_TMPDIR points inside an enrolled checkout.
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};
use tempfile::TempDir;

pub fn tempdir() -> io::Result<TempDir> {
    project_in(&std::env::temp_dir())
}

pub fn project_in(parent: &Path) -> io::Result<TempDir> {
    let dir = tempfile::tempdir_in(parent)?;
    // This marker is recognized before looking at any ancestor. Do not
    // initialize .hiai: some tests intentionally require an empty mailbox.
    fs::create_dir(dir.path().join(".git"))?;
    Ok(dir)
}

pub fn child(program: impl AsRef<OsStr>, root: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(root).env_clear();
    for name in [
        "SystemRoot",
        "WINDIR",
        "SystemDrive",
        "LANG",
        "ComSpec",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    for name in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "PATH",
    ] {
        cmd.env(name, root);
    }
    cmd.env("CODEX_HOME", root.join("codex")).env(
        "CODEX_APP_RUNTIME_CLI_PATH",
        root.join("uninstalled/codex.exe"),
    );
    cmd
}

/// The only ancestor mailbox in this regression is an invalid, synthetic
/// SQLite file. On Windows deny all sharing while the child commands run.
pub fn with_sentinel(check: impl FnOnce(&Path)) -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    let mailbox = parent.path().join(".hiai");
    fs::create_dir(&mailbox)?;
    let sentinel = mailbox.join("mail.sqlite3");
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let mut held = options.open(&sentinel)?;
    const FIXTURE: &[u8] = b"synthetic ancestor - not a SQLite database";
    held.write_all(FIXTURE)?;
    let project = project_in(parent.path())?;
    check(project.path());
    assert!(project.path().join(".hiai/mail.sqlite3").is_file());
    drop(held);
    assert_eq!(fs::read(&sentinel)?, FIXTURE);
    assert_eq!(fs::read_dir(mailbox)?.count(), 1);
    Ok(())
}
