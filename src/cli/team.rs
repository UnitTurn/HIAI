//! Team administration and relay commands retain the core team workflows.
use super::{args::TeamCmd, project};
use crate::{identity, store::Store};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{env, path::Path, time::Duration};

pub(super) fn run(dir: Option<&Path>, cmd: TeamCmd) -> Result<Value> {
    let root = if dir.is_none() && matches!(cmd, TeamCmd::Init) {
        env::current_dir()?
    } else {
        project(dir)?
    };
    team_cmd(&root, cmd)
}

fn team_cmd(root: &Path, cmd: TeamCmd) -> Result<Value> {
    use crate::{team, team_registry};
    match cmd {
        TeamCmd::Duties => {
            let actual = root.canonicalize().context("找不到团队目录")?;
            ensure!(
                crate::routing::from_dir(&actual).as_deref() == Some(actual.as_path()),
                "不能为未初始化的目录或其他项目更新职责"
            );
            team::apply_duties(&Store::open_registered(&actual)?)
        }
        TeamCmd::Sidebar {
            role,
            sync,
            receipt,
        } => {
            let db = Store::inspect(root)?;
            crate::desktop::sidebar_command(&db, &role, sync, receipt.as_deref())
        }
        TeamCmd::Bind { role, address } => {
            let peer = address
                .or(identity::detect(None)?)
                .context("请指定本项目已登记的原会话地址，或在原会话中运行")?;
            crate::native_roles::change(&mut Store::open(root)?, &role, Some(peer), None)
        }
        TeamCmd::Unbind { role } => {
            crate::native_roles::change(&mut Store::open(root)?, &role, None, None)
        }
        TeamCmd::Relay {
            from,
            to,
            task,
            key,
            timeout,
        } => {
            let mut db = Store::open(root)?;
            let who = if let Some(p) = identity::detect(None)? {
                db.register(p, "present", "cli")?;
                p
            } else {
                team::operator_id(&db)?.context("未启动团队")?
            };
            crate::delivery::relay(
                &mut db,
                who,
                &from,
                &to,
                &task,
                Duration::from_secs(timeout),
                key.as_deref(),
            )
        }
        TeamCmd::Init => {
            let spec = team::write_config(root, None, team::SAMPLE)?;
            Ok(json!({"created":root.join("team.toml"),"team":spec}))
        }
        TeamCmd::Check | TeamCmd::Up { dry_run: true, .. } => {
            let spec = team_registry::load(root)?;
            Ok(json!({"valid":true,"name":spec.name,"members":spec.members,"dry_run":true}))
        }
        TeamCmd::Up {
            verify,
            fresh,
            replace,
            timeout,
            ..
        } => {
            let raw = team::config(root)?.context("未找到 team.toml，请运行 hiai team init")?;
            team_registry::parse(&raw)?;
            let db = Store::open(root)?;
            team::start(
                &db,
                Some(&raw),
                Duration::from_secs(timeout),
                verify,
                fresh,
                replace.as_deref(),
            )
        }
        TeamCmd::Down => team::stop(&Store::open(root)?),
        TeamCmd::Status => {
            if root.join(".hiai/mail.sqlite3").exists() {
                team::status(&Store::inspect(root)?)
            } else if let Some(file) = team::config(root)? {
                let spec = team_registry::parse(&file)?;
                Ok(json!({"state":"draft","name":spec.name,"members":spec.members}))
            } else {
                Ok(json!({"state":"empty","members":[]}))
            }
        }
    }
}
