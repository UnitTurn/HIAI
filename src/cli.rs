//! Parse at the edge and route once. Global callbacks never run project
//! discovery; business workflows are shared with the authenticated workbench.
mod args;
mod auth;
mod collaboration;
mod mail;
mod runtime;
mod team;

use crate::{global::Profile, store::Store};
use anyhow::{Result, ensure};
pub use args::{Action, Cli};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read},
    path::{Path, PathBuf},
};

fn project(dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = dir {
        return Ok(p.to_owned());
    }
    let here = env::current_dir()?;
    Ok(here
        .ancestors()
        .find(|p| {
            p.join(".hiai").symlink_metadata().is_ok()
                || p.join(".git").symlink_metadata().is_ok()
                || p.join("team.toml").symlink_metadata().is_ok()
        })
        .map(Path::to_path_buf)
        .unwrap_or(here))
}
fn stdin(max: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    io::stdin().take(1 + max as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "输入超过长度限制");
    Ok(bytes)
}

fn explicit_or_here(dir: Option<&Path>) -> Result<PathBuf> {
    // Never install or detach hooks on an inferred parent.
    Ok(match dir {
        Some(p) => p.to_owned(),
        None => env::current_dir()?,
    })
}

pub fn run(cli: Cli) -> Result<Value> {
    run_checked(cli, crate::agy_origin::desktop_tool)
}

fn run_checked(cli: Cli, verify: fn() -> bool) -> Result<Value> {
    use Action::*;
    if env::var_os("HIAI_MANAGED_SESSION").is_some() {
        if matches!(cli.cmd, Hook { .. }) {
            return Ok(json!({}));
        }
        anyhow::bail!("托管进程只能通过当前宿主回答，不能作为操作员启动 HIAI");
    }
    let dir = cli.project.as_deref();
    match cli.cmd {
        Projects => Ok(crate::projects::Library::new(None)?.catalog()?.0),
        Daemon { command } => {
            ensure!(
                cli.as_peer.is_none() && dir.is_none(),
                "后台命令不能指定项目或会话身份"
            );
            crate::daemon::command(command)
        }
        Health { command } => {
            ensure!(cli.as_peer.is_none(), "巡检不接受 --as 指定身份");
            crate::health::command(command, dir)
        }
        Board { port, no_open, fps } => runtime::board(port, no_open, fps),
        Ui { port, no_open, all } => runtime::ui(dir, port, no_open, all),
        Team { command } => team::run(dir, command),
        Install { global, dry_run } => runtime::configure(dir, global, false, dry_run),
        Uninstall { global, dry_run } => runtime::configure(dir, global, true, dry_run),
        Hook {
            global,
            host,
            watch,
            seconds,
        } => runtime::callback(dir, global, host, watch, seconds),
        WakeReceiver { id } => {
            ensure!(
                cli.as_peer.is_none() && dir.is_some(),
                "内部唤醒必须限定项目"
            );
            runtime::wake(&project(dir)?, id)
        }
        Deliver { id } => runtime::deliver(&project(dir)?, id),
        Doctor => Ok(Profile::discover()?.doctor(&project(dir)?.canonicalize()?)),
        Detach => Profile::discover()?.detach(&explicit_or_here(dir)?),
        Stats { hours } => crate::stats::report(&Store::inspect(&project(dir)?)?, hours),
        Usage { hours } => {
            ensure!(cli.as_peer.is_none(), "桌面用量不接受 --as 指定会话");
            crate::meter::report(&project(dir)?, hours)
        }
        Task { .. } | Memory { .. } | Coord { .. } | Discuss { .. } | Capability { .. } => {
            collaboration::run(&cli, &project(dir)?, verify)
        }
        Ack { id } => {
            let root = project(dir)?;
            let actor = auth::task_identity(&cli, &root, verify)?;
            crate::mailbox::acknowledge(&root, actor, id)
        }
        Init
        | Peers
        | Whoami
        | Send { .. }
        | Ask { .. }
        | Reply { .. }
        | Read { .. }
        | Inbox { .. }
        | Status { .. } => {
            let root = if matches!(cli.cmd, Init) {
                Profile::discover()?.preflight(&explicit_or_here(dir)?)?
            } else {
                project(dir)?
            };
            mail::run(cli, &root, verify)
        }
    }
}

#[cfg(all(test, windows))]
#[path = "receipt_tests.rs"]
mod receipt_tests;

#[cfg(test)]
mod tests;
