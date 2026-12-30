//! Construct identities in one place before opening a user-controlled
//! stream. Host callbacks and internal receivers must not enter this path.
use super::{Action, Cli};
use crate::{
    global::Profile,
    identity::{self, Host, Peer},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use std::{env, path::Path};

// This is only a syntax filter. The roster must still match the exact role
// (not a display title) under the team gate and again at insertion.
pub(super) fn mixed_action(cmd: &Action) -> bool {
    match cmd {
        Action::Task { .. }
        | Action::Memory { .. }
        | Action::Coord { .. }
        | Action::Capability { .. }
        | Action::Discuss { .. } => true,
        Action::Read { .. }
        | Action::Ack { .. }
        | Action::Inbox { all: false, .. }
        | Action::Reply { .. } => true,
        Action::Send { to, .. } | Action::Ask { to, .. } => {
            to.strip_prefix('@').is_some_and(|role| {
                !role.is_empty()
                    && !role.contains(['@', ':'])
                    && !role.chars().any(char::is_whitespace)
            })
        }
        _ => false,
    }
}

/// An ambiguous environment never authorizes a sender override. Require the
/// same verified AGY desktop invocation for receipts and outgoing role mail.
fn mixed_mailbox(cli: &Cli, agy: Peer, readonly: bool, verify: fn() -> bool) -> Result<Store> {
    let root = cli.project.as_deref().context(identity::MIXED)?;
    ensure!(
        mixed_action(&cli.cmd) && cli.as_peer == Some(agy) && identity::primary_desktop(agy),
        "{}",
        identity::MIXED
    );
    let root =
        crate::routing::local_root(root).context("双宿主收信需要通知中的本地项目绝对路径")?;
    ensure!(
        crate::routing::from_dir(&root).as_deref() == Some(root.as_path()),
        "双宿主收信仅限当前原会话已登记的项目"
    );
    let db = if readonly {
        Store::inspect(&root)?
    } else {
        Store::open_registered(&root)?
    };
    verify_desktop(&db, agy, verify)?;
    Ok(db)
}

fn verify_desktop(db: &Store, agy: Peer, verify: fn() -> bool) -> Result<()> {
    ensure!(
        db.active_agy_hook(agy)? && !crate::team::managed(db, agy)?,
        "未确认本项目的 AGY 原会话处于当前调用中。请由原会话触发新一轮接收钩子后重试"
    );
    ensure!(
        verify(),
        "无法确认命令由 AGY 桌面服务发起，拒绝在双宿主环境中选取身份"
    );
    Ok(())
}

// A mixed sender can block on terminal input. Do not let that wait keep a
// stale proof alive, including for a reply to an existing message.
pub(super) fn recheck_input(
    root: &Path,
    origin: identity::Origin,
    verify: fn() -> bool,
) -> Result<()> {
    if let identity::Origin::Mixed { agy } = origin {
        ensure!(
            identity::origin()? == origin
                && identity::primary_desktop(agy)
                && crate::routing::from_dir(root).as_deref() == Some(root),
            "输入期间原会话或项目已变化"
        );
        verify_desktop(&Store::inspect(root)?, agy, verify)?;
    }
    Ok(())
}

// Never route a task command through the implicit CLI registration path.
// Keep the grant and binding generation across potentially blocking stdin.
pub(super) fn task_identity(
    cli: &Cli,
    root: &Path,
    verify: fn() -> bool,
) -> Result<(Option<Peer>, String, Option<String>)> {
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("任务仅限已登记的本机项目")?;
    let origin = identity::origin()?;
    let (db, peer) = match origin {
        identity::Origin::None => {
            ensure!(cli.as_peer.is_none(), "任务不接受单独使用 --as 指定角色");
            // A malformed or incomplete host identity cannot become a local operator.
            for name in [
                "CODEX_THREAD_ID",
                "CODEX_SESSION_ID",
                "ANTIGRAVITY_CONVERSATION_ID",
                "AGY_CONVERSATION_ID",
                "ANTIGRAVITY_SESSION_ID",
                "ANTIGRAVITY_AGENT_ID",
                "GEMINI_CONVERSATION_ID",
                "ANTIGRAVITY_PARENT_CONVERSATION_ID",
            ] {
                ensure!(
                    env::var_os(name).is_none_or(|v| v.is_empty()),
                    "任务宿主身份不完整"
                );
            }
            return Ok((None, grant, None));
        }
        identity::Origin::Mixed { agy } => {
            let db = mixed_mailbox(cli, agy, true, verify)?;
            ensure!(
                crate::routing::from_dir(&env::current_dir()?).as_deref() == Some(root.as_path()),
                "双宿主任务仅限当前原会话所属项目"
            );
            (db, agy)
        }
        identity::Origin::Native(peer) => {
            ensure!(
                cli.as_peer.is_none_or(|specified| specified == peer),
                "会话身份与宿主不符"
            );
            match peer.host {
                Host::Codex => {
                    for name in ["CODEX_THREAD_ID", "CODEX_SESSION_ID"] {
                        ensure!(
                            env::var_os(name).is_none_or(|v| v.is_empty()
                                || v.to_str().and_then(|s| Peer::new(Host::Codex, s).ok())
                                    == Some(peer)),
                            "Codex 原会话标识不一致"
                        );
                    }
                }
                Host::Agy => ensure!(
                    identity::primary_desktop(peer),
                    "AGY 任务需要桌面原会话主身份"
                ),
                _ => anyhow::bail!("仅支持已绑定的桌面原会话"),
            }
            (Store::inspect(&root)?, peer)
        }
    };
    ensure!(
        db.root == root && !crate::team::managed(&db, peer)?,
        "无法核实任务原会话"
    );
    if peer.host == Host::Agy {
        ensure!(
            db.active_agy_hook(peer)?,
            "需要当前 AGY 原会话的有效接收钩子"
        );
    }
    let pin = crate::native_roles::pins(&db.conn)?
        .into_iter()
        .find(|p| p.peer == peer)
        .context("当前原会话尚未绑定任务角色")?;
    Ok((Some(peer), grant, Some(pin.token)))
}

pub(super) struct Mailbox {
    pub db: Store,
    pub identity: Option<Peer>,
    pub enrolled: bool,
    pub origin: identity::Origin,
}

pub(super) fn mailbox(cli: &Cli, root: &Path, verify: fn() -> bool) -> Result<Mailbox> {
    let origin = identity::origin()?;
    let readonly = matches!(
        cli.cmd,
        Action::Peers | Action::Status { .. } | Action::Inbox { peek: true, .. }
    );
    let db = if let identity::Origin::Mixed { agy } = origin {
        mixed_mailbox(cli, agy, readonly, verify)?
    } else if readonly {
        Store::inspect(root)?
    } else {
        Store::open(root)?
    };
    let native = match origin {
        identity::Origin::None => None,
        identity::Origin::Native(peer) => Some(peer),
        identity::Origin::Mixed { agy } => Some(agy),
    };
    if let (Some(peer), Some(requested)) = (native, cli.as_peer) {
        ensure!(peer == requested, "会话身份与宿主不符");
    }
    let identity = match native.or(cli.as_peer) {
        Some(peer) => Some(peer),
        None => crate::team::operator_id(&db)?,
    };
    if native.is_none()
        && let Some(peer) = cli.as_peer
    {
        ensure!(
            db.state(peer)?.is_some(),
            "未登记的地址不能通过 --as 添加到此项目"
        );
        ensure!(
            !crate::team::managed(&db, peer)? && peer.host != Host::Operator,
            "不能通过 --as 代替团队角色发言"
        );
        if matches!(
            cli.cmd,
            Action::Send { .. } | Action::Ask { .. } | Action::Reply { .. }
        ) {
            ensure!(
                !crate::native_roles::pins(&db.conn)?
                    .iter()
                    .any(|p| p.peer == peer),
                "请在绑定的原会话中发送，不能通过 --as 冒充原会话角色"
            );
        }
    }
    let enrolled = matches!(cli.cmd, Action::Init) && Profile::discover()?.enroll(&db.root)?;
    // A dual-host invocation must not register, revive or extend its own proof.
    if !readonly
        && !matches!(origin, identity::Origin::Mixed { .. })
        && let Some(p) = identity
        && (p.host == Host::Operator
            || !matches!(cli.cmd, Action::Send { .. } | Action::Ask { .. }))
    {
        db.register(p, "present", "cli")?
    }
    Ok(Mailbox {
        db,
        identity,
        enrolled,
        origin,
    })
}
