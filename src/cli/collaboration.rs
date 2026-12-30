//! Route a typed request to the same workflow used by the workbench.
//! A blocked stdin or long event wait must not cross a grant or role change.
use super::{Action, Cli, auth::task_identity, stdin};
use crate::{
    identity::Peer,
    task_io::{self, TaskCommand},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::path::Path;

type Workflow = fn(&Path, Option<Peer>, Value) -> Result<Value>;

pub(super) fn run(cli: &Cli, root: &Path, verify: fn() -> bool) -> Result<Value> {
    let identity = task_identity(cli, root, verify)?;
    let (request, run): (Value, Workflow) = match &cli.cmd {
        Action::Task {
            command: c @ TaskCommand::Context { .. },
        } => (c.request(stdin)?, task_io::coordinate),
        Action::Task { command } => (command.request(stdin)?, task_io::execute),
        Action::Memory { command } => (command.request(stdin)?, task_io::coordinate),
        Action::Coord { command } => (command.request(stdin)?, task_io::coordinate),
        Action::Discuss { command } => (command.request(stdin)?, crate::discuss::run),
        Action::Capability { command } => (command.request(stdin)?, crate::capabilities::run),
        _ => unreachable!("not a collaboration request"),
    };
    ensure!(
        task_identity(cli, root, verify)? == identity,
        "任务身份、项目或角色已发生变化，请重新查看"
    );
    let waiting = request["op"] == "events" && request["wait"].as_u64().is_some_and(|n| n > 0);
    let result = run(root, identity.0, request)?;
    if waiting {
        ensure!(
            task_identity(cli, root, verify)? == identity,
            "等待期间身份或登记已变化，请重新连接"
        );
    }
    Ok(result)
}
