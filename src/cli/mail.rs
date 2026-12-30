//! The authenticated mailbox is distinct from project control and hooks.
use super::{Action, Cli, auth, stdin};
use crate::intent::Kind;
use crate::mailbox;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn run(cli: Cli, root: &Path, verify: fn() -> bool) -> Result<Value> {
    if matches!(cli.cmd, Action::Peers) && !root.join(".hiai/mail.sqlite3").exists() {
        ensure!(root.is_dir(), "项目路径无效");
        return Ok(json!({"peers":[],"initialized":false}));
    }
    let auth::Mailbox {
        mut db,
        identity,
        origin,
        enrolled,
    } = auth::mailbox(&cli, root, verify)?;
    let base = db.root.clone();
    let resolve_input = |arg: String| -> Result<String> {
        if arg != "-" {
            return Ok(arg);
        }
        let body = String::from_utf8(stdin(16384)?)?;
        auth::recheck_input(&base, origin, verify)?;
        Ok(body)
    };
    let who = || {
        identity
            .context("找不到宿主会话。请从原会话执行，或使用已知的 --as codex:<UUID> / agy:<UUID>")
    };
    match cli.cmd {
        Action::Init => Ok(
            json!({"project":db.root,"identity":identity.map(|p|p.to_string()),"version":env!("CARGO_PKG_VERSION"),
                "global_enabled":enrolled}),
        ),
        Action::Whoami => {
            let me = who()?;
            let member = crate::native_roles::active_member(&db, me)?;
            Ok(json!({"address":me.to_string(),"project":db.root,
                "role":member.as_ref().map(|m|m.role.as_str()),"title":member.as_ref().map(|m|m.title.as_str()),
                "instructions":member.as_ref().map(|m|m.instructions.as_str())}))
        }
        Action::Peers => Ok(json!({"peers":crate::codex_status::sessions(&db)?})),
        Action::Send { to, msg } => {
            mailbox::addressed(&mut db, origin, who()?, &to, msg.into(), 0, resolve_input)
        }
        Action::Ask {
            to,
            mut msg,
            timeout,
        } => {
            ensure!(
                !msg.silent
                    && !msg.notify
                    && matches!(
                        msg.kind,
                        None | Some(Kind::Question | Kind::Task | Kind::Alert)
                    ),
                "ask 只接受 question、task 或 alert。静默通知请使用 send"
            );
            msg.kind.get_or_insert(Kind::Question);
            mailbox::addressed(
                &mut db,
                origin,
                who()?,
                &to,
                msg.into(),
                timeout,
                resolve_input,
            )
        }
        Action::Reply {
            id,
            msg,
            resume,
            timeout,
        } => mailbox::reply(
            &mut db,
            who()?,
            id,
            msg.into(),
            resume,
            timeout,
            resolve_input,
        ),
        Action::Status { id } => mailbox::status(&db, who()?, id),
        Action::Read { id } => mailbox::read(&db, who()?, id),
        Action::Inbox {
            peek,
            all,
            only,
            silent,
        } => mailbox::inbox(&mut db, who()?, peek, all, &only, silent),
        _ => unreachable!("only mailbox actions are routed here"),
    }
}
