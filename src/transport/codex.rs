//! Codex-specific discovery, queue/steer admission and host receipts.
use super::{
    NativeOutcome, Observation, Origin, Peer, Route, Store, Transaction, Turn, child::Receipt,
    send_reference,
};
use crate::{
    codex_steer::{self, Outcome},
    identity::Host,
};
use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command, time::Duration};

const PROXY_BUDGET: Duration = Duration::from_millis(1800);

pub(super) fn plan(
    root: &Path,
    tx: &Transaction<'_>,
    to: Peer,
    id: &str,
    state: &str,
    observed: Observation,
) -> Result<Route> {
    if matches!(state, "ended" | "present" | "idle") {
        return Ok(
            match crate::wake::reserve(root, tx, to, id, state, observed)? {
                "waking" => Route::Wake,
                "pushing" => Route::Native,
                local => Route::Local(local),
            },
        );
    }
    if state == "active"
        && let Some(turn) = crate::codex_turn::current(tx, to)?
    {
        return Ok(Route::Active(turn));
    }
    Ok(Route::Native)
}

// A Codex notification targets the UUID on the command line. Neither the
// sender's session nor a parent AgentAPI connection is part of its authority.
pub(crate) fn isolate_codex(cmd: &mut Command) {
    crate::providers::clear_origin(cmd);
    cmd.env_remove("ANTIGRAVITY_LS_ADDRESS")
        .env_remove("ANTIGRAVITY_CSRF_TOKEN")
        .env_remove("ANTIGRAVITY_PROJECT_ID");
}
#[test]
fn codex_notification_drops_origin_and_agentapi_context_only_on_the_child() {
    let mut cmd = Command::new("not-launched");
    let inherited = [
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
        "HIAI_MANAGED_SESSION",
        "HIAI_DESKTOP_CREATOR",
        "ANTIGRAVITY_LS_ADDRESS",
        "ANTIGRAVITY_CSRF_TOKEN",
        "ANTIGRAVITY_PROJECT_ID",
    ];
    for key in inherited {
        cmd.env(key, "parent");
    }
    cmd.env("CODEX_HOME", "user-selected");
    isolate_codex(&mut cmd);
    for key in inherited {
        assert!(
            cmd.get_envs().any(|(k, v)| k == key && v.is_none()),
            "{key}"
        );
    }
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "CODEX_HOME" && v.is_some_and(|v| v == "user-selected"))
    );
}

/// Prefer the Desktop runtime on Windows, including when invoked by Antigravity.
#[cfg(windows)]
fn packaged_codex() -> Option<std::path::PathBuf> {
    let ps = Path::new(&std::env::var_os("SystemRoot")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut discover = Command::new(ps);
    discover.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "(Get-AppxPackage -Name OpenAI.Codex | Select-Object -First 1).PackageFullName",
    ]);
    let bytes = super::run_child(discover, "Codex package lookup").ok()?;
    let package = std::str::from_utf8(&bytes).ok()?.trim();
    if !package.starts_with("OpenAI.Codex_")
        || !package.ends_with("__2p2nqsd0c76g0")
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    let exe = Path::new(&std::env::var_os("ProgramFiles")?)
        .join("WindowsApps")
        .join(package)
        .join("app/resources/codex.exe");
    exe.is_file().then_some(exe)
}

pub(crate) fn command() -> Result<Command> {
    let bin = std::env::var_os("CODEX_APP_RUNTIME_CLI_PATH");
    if let Some(p) = bin {
        let path = Path::new(&p);
        ensure!(
            path.is_absolute()
                && path.is_file()
                && matches!(
                    path.file_name().and_then(|s| s.to_str()),
                    Some("codex" | "codex.exe")
                ),
            "Codex 程序路径无效"
        );
        return Ok(Command::new(path));
    }
    #[cfg(windows)]
    {
        if let Some(path) = packaged_codex() {
            return Ok(Command::new(path));
        }
        let home = std::env::var_os("USERPROFILE").context("USERPROFILE unavailable")?;
        let cli =
            Path::new(&home).join("AppData/Roaming/npm/node_modules/@openai/codex/bin/codex.js");
        if cli.is_file() {
            let mut n = Command::new("node.exe");
            n.arg(cli);
            return Ok(n);
        }
        Ok(Command::new("codex.exe"))
    }
    #[cfg(not(windows))]
    {
        Ok(Command::new("codex"))
    }
}

fn render(db: &Store, to: Peer, ids: &[String]) -> Result<String> {
    if ids.is_empty() {
        return Ok(String::new());
    }
    crate::direct::render(db, to, ids).or_else(|_| crate::direct::reference(db, to, ids))
}

pub(super) const QUEUE: Receipt = Receipt {
    kind: "Codex queue",
    accepted: "codex_queued",
    matches: |bytes, to| queue_id(bytes, to).is_some(),
};

pub(crate) fn queue_id(bytes: &[u8], to: Peer) -> Option<&str> {
    let suffix = format!(" for thread {}.", to.id);
    std::str::from_utf8(bytes)
        .ok()?
        .trim()
        .strip_prefix("Queued message ")?
        .strip_suffix(&suffix)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == *id))
}

pub(super) fn submit(
    db: &Store,
    ids: &[String],
    to: Peer,
    origin: Origin,
    hooked: bool,
) -> NativeOutcome {
    codex_steer::trace("native_check_pin");
    if hooked
        && crate::native_roles::pins(&db.conn).is_ok_and(|pins| pins.iter().any(|p| p.peer == to))
    {
        let outcome = codex_steer::deliver(&db.root, to, None, PROXY_BUDGET, || {
            let _guard = origin
                .is_notice()
                .then(|| crate::task_io::admit_batch(db, ids, to))
                .transpose()
                .ok()?;
            codex_steer::trace("queue_render");
            let payload = render(db, to, ids).ok()?;
            codex_steer::trace(if payload.is_empty() {
                "empty"
            } else if payload.contains("\n[") {
                "packet"
            } else {
                "reference_only"
            });
            (!payload.is_empty()).then_some(payload)
        });
        match outcome {
            Outcome::Accepted => return NativeOutcome::Accepted("codex_queued"),
            Outcome::Uncertain => {
                return NativeOutcome::Unknown("Codex 原生队列提交结果未确认".into());
            }
            Outcome::Unavailable => {}
        }
    }
    codex_steer::trace("legacy_reference");
    send_reference(db, ids, to, origin, hooked, QUEUE, |cue| {
        let mut cmd = command()?;
        isolate_codex(&mut cmd);
        cmd.args(["queue", "--thread", &to.id.to_string(), "--message", cue]);
        Ok(cmd)
    })
}

/// None means no reservation survived this attempt. Replanning, if any, is
/// the engine's responsibility. Never replan on a missing or late receipt.
pub(crate) fn steer(
    db: &Store,
    id: &str,
    to: Peer,
    turn: &Turn,
    origin: Origin,
) -> Result<Option<NativeOutcome>> {
    ensure!(to.host == Host::Codex, "仅 Codex 原会话支持在位引导");
    let mut reservation = Ok(Vec::new());
    let outcome = codex_steer::deliver(&db.root, to, Some(&turn.id), PROXY_BUDGET, || {
        let _guard = origin
            .is_notice()
            .then(|| crate::task_io::admit(db, id, to))
            .transpose()
            .ok()?;
        reservation = if origin.is_notice() {
            db.reserve_steer(to, turn, id)
                .map(|won| if won { vec![id.to_owned()] } else { vec![] })
        } else {
            db.reserve_live(to, turn, id, true)
        };
        let ids = reservation.as_ref().ok()?;
        render(db, to, ids).ok().filter(|s| !s.is_empty())
    });
    let reserved = reservation?;
    if reserved.is_empty() {
        return Ok(None);
    }
    let mut settled = true;
    for original in &reserved {
        settled &= db.finish_steer(original, outcome).unwrap_or(false);
    }
    if !settled {
        return Ok(Some(NativeOutcome::Unknown(
            "原通知已由其他回执处理，不会重新投递".into(),
        )));
    }
    Ok(match outcome {
        Outcome::Accepted => Some(NativeOutcome::Accepted("codex_steered")),
        Outcome::Uncertain => Some(NativeOutcome::Unknown(
            "当前轮通知回执不确定，已保留收件记录，不会自动重投".into(),
        )),
        Outcome::Unavailable => None,
    })
}
