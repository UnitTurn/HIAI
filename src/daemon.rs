//! Per-user background ownership. The broker uses local file locks and file
//! notifications; it exposes no network endpoint or arbitrary command runner.
mod control;
mod monitor;
mod process;
mod release_notices;
mod startup;
mod state;

use crate::health::Ports;
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::Deserialize;
use serde_json::{Value, json};
use state::Dir;
use std::fs;
use tempfile::NamedTempFile;
use uuid::Uuid;

#[derive(Subcommand)]
pub(crate) enum Command {
    /// 启动独立后台。重复启动返回现有实例。
    Start,
    /// 查看后台、版本和登录自启状态。
    Status,
    /// 请求后台完成当前投递后退出，保留所有待办。
    Stop,
    /// 安全停止旧实例并由当前版本接管。
    Restart,
    /// 查看或设置本用户登录时启动。仅由命令行显式配置。
    Autostart {
        #[command(subcommand)]
        action: Option<Login>,
    },
    #[command(hide = true)]
    Supervise { generation: Uuid },
    #[command(hide = true)]
    Worker { generation: Uuid },
}

#[derive(Subcommand)]
pub(crate) enum Login {
    Status,
    Enable,
    Disable,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Operation {
    Start,
    Stop,
    Restart,
}

pub(crate) fn command(command: Option<Command>) -> Result<Value> {
    match command.unwrap_or(Command::Status) {
        Command::Start => manage(Operation::Start),
        Command::Stop => manage(Operation::Stop),
        Command::Restart => manage(Operation::Restart),
        Command::Status => status(),
        Command::Autostart { action } => {
            let enabled = match action.unwrap_or(Login::Status) {
                Login::Enable => Some(true),
                Login::Disable => Some(false),
                Login::Status => None,
            };
            if let Some(enabled) = enabled {
                startup::set(enabled)?;
                if let Some(dir) = Dir::open(false)? {
                    dir.pulse()
                }
            }
            Ok(json!({"autostart":startup::status()?}))
        }
        Command::Supervise { generation } => {
            control::supervise(generation)?;
            Ok(json!({"state":"stopped"}))
        }
        Command::Worker { generation } => {
            monitor::run(generation)?;
            Ok(json!({"state":"stopped"}))
        }
    }
}

pub(crate) fn manage(op: Operation) -> Result<Value> {
    control::operate(op)?;
    status()
}

// The OS lock, not a remembered PID, is authoritative. During a supervised
// restart let the workbench wait for the new worker. If the supervisor
// itself is gone, an existing worker may still hold its own lease.
pub(crate) fn running() -> bool {
    Dir::open(false)
        .ok()
        .flatten()
        .and_then(|d| d.occupied().ok())
        .unwrap_or(false)
}

/// An older supervisor can own both locks without understanding task pulses.
/// Unknown versions use the idempotent foreground path for native tasks only.
pub(crate) fn handles_tasks() -> bool {
    let Ok(Some(dir)) = Dir::open(false) else {
        return false;
    };
    let Ok(Some(report)) = dir.report() else {
        return false;
    };
    report.version == env!("CARGO_PKG_VERSION")
        && !report.failed
        && report.worker.is_some()
        && dir.held("worker.lock").unwrap_or(false)
        && dir.wanted(report.generation).unwrap_or(false)
}

fn status() -> Result<Value> {
    let launch = startup::status().ok();
    let mut s = json!({"state":"stopped","running":false,"pid":null,"version":null,
        "supervised":false,"autostart":launch,"restarts":0,"since_ms":null});
    let Some(dir) = Dir::open(false)? else {
        return Ok(s);
    };
    if let Some(counts) = release_notices::status(&dir) {
        s["release_notices"] = counts;
    }
    let supervisor = dir.held("supervisor.lock")?;
    let worker = dir.held("worker.lock")?;
    let report = dir.report()?;
    if !supervisor && !worker {
        if let Some(r) = report.filter(|r| r.failed) {
            s["state"] = json!("unavailable");
            s["restarts"] = json!(r.restarts);
        }
        return Ok(s);
    }
    s["supervised"] = json!(supervisor);
    let Some(r) = report else {
        s["state"] = json!("starting");
        return Ok(s);
    };
    ensure!(
        r.version.len() <= 48
            && r.version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'+'),
        "后台版本记录无效"
    );
    let wanted = dir.wanted(r.generation)?;
    let ready = wanted && worker && r.worker.is_some();
    s["state"] = json!(if !wanted {
        "stopping"
    } else if ready {
        "running"
    } else {
        "starting"
    });
    s["version"] = json!(r.version);
    s["running"] = json!(ready);
    s["since_ms"] = json!(r.since_ms);
    s["restarts"] = json!(r.restarts);
    if ready {
        s["pid"] = json!(r.worker);
    }
    Ok(s)
}

pub(crate) fn panel_status() -> Value {
    status().unwrap_or_else(|_|json!({"state":"unavailable","running":false,"pid":null,"version":null,"autostart":null}))
}

// One ephemeral lease per *global* UI. No URL fragment, authentication
// token or root is advertised. A crashed UI's stale file has no live lock.
pub(crate) fn advertise(ports: Ports) -> Result<NamedTempFile> {
    let d = Dir::existing()?;
    let name = format!("ui-{}-{}-", ports.ui, ports.board);
    let file = tempfile::Builder::new()
        .prefix(&name)
        .suffix(".lease")
        .tempfile_in(&d.0)?;
    file.as_file().try_lock().context("工作台实例登记失败")?;
    Ok(file)
}

pub(crate) fn workbench_ports() -> Option<Ports> {
    let d = Dir::existing().ok()?;
    for f in fs::read_dir(&d.0).ok()?.flatten() {
        let Some(name) = f.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.ends_with(".lease") || !name.starts_with("ui-") {
            continue;
        }
        let mut parts = name.split('-').skip(1);
        let (Some(ui), Some(board)) = (
            parts.next().and_then(|x| x.parse::<u16>().ok()),
            parts.next().and_then(|x| x.parse::<u16>().ok()),
        ) else {
            continue;
        };
        if ui > 0 && board > 0 && ui != board && d.held(&name).unwrap_or(false) {
            return Some(Ports { ui, board });
        }
    }
    None
}
