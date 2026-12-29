//! Temporary project discussions. The caller authenticates the host, and
//! the discussion transaction verifies the current project and seat.
mod command;
mod group;
mod input;
mod storage;
#[cfg(test)]
mod tests;

use crate::{
    capabilities,
    global::Profile,
    identity::Peer,
    projects::Library,
    store::{Store, now},
    task_io,
    tasks::{
        self,
        roster::{Pin, Roster},
    },
    team,
};
use anyhow::{Context, Result, ensure};
pub(crate) use command::{CapabilityCommand, DiscussCommand};
use group::Group;
use input::Request;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

struct Scope<'a> {
    db: &'a Store,
    grant: &'a str,
    team: Roster,
    actor: Option<Peer>,
    me: Pin,
    at: i64,
}

impl Scope<'_> {
    fn handle(&self, req: &Request<'_>) -> Result<(Value, Vec<String>)> {
        let mut result = json!({"actor":self.me.role,"groups":[],"group":null,"messages":[],
            "next_after":0,"has_more":false,"duplicate":false,"notifications":[]});
        if req.key.is_some() {
            self.db.conn.execute_batch(storage::SCHEMA)?;
        } else if !storage::installed(&self.db.conn)? {
            ensure!(req.op == "list", "讨论不存在或当前身份无权访问");
            return Ok((result, vec![]));
        }
        if req.op == "list" {
            let mut views = Vec::new();
            for id in storage::mine(self)? {
                let group = Group::load(self, &id)?;
                views.push(group.view(self, false)?);
            }
            result["groups"] = Value::Array(views);
            return Ok((result, vec![]));
        }
        let prior = storage::replay(self, req)?;
        let duplicate = prior.is_some();
        let mut ids = Vec::new();
        let room = match prior {
            Some(id) => id,
            None if req.op == "create" => Group::create(self, req)?,
            None => {
                let id = req.id.context("缺少讨论编号")?;
                if req.key.is_some() {
                    let group = Group::load(self, id)?;
                    ids = group.change(self, req)?;
                }
                id.to_string()
            }
        };
        if let Some(key) = req.key
            && !duplicate
        {
            storage::remember(self, key, req.value, &room)?;
        }
        let group = Group::load(self, &room)?;
        let view = group.view(self, true)?;
        result["group"] = view.clone();
        result["groups"] = json!([view]);
        result["duplicate"] = json!(duplicate);
        group.page(self, req, &mut result)?;
        Ok((result, ids))
    }
}

pub(crate) fn run(root: &Path, actor: Option<Peer>, request: Value) -> Result<Value> {
    let req = Request::parse(&request)?;
    let write = req.key.is_some();
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("讨论仅限已登记的项目")?;
    let library = Library::new(None)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let enrollment = write.then(|| tasks::enrollment(&root)).transpose()?;
    let gate = write.then(|| team::gate(&root, false)).transpose()?;
    let db = if write {
        Store::open_registered(&root)?
    } else {
        Store::inspect(&root)?
    };
    let behavior = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, behavior)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let team = Roster::load(&db)?;
    let me = team.actor(&db, actor, None)?;
    let scope = Scope {
        db: &db,
        grant: &grant,
        team,
        actor,
        me,
        at: now(),
    };
    let (mut result, ids) = scope.handle(&req)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    if write {
        ensure!(
            Roster::load(&db)? == scope.team && scope.team.actor(&db, actor, None)? == scope.me,
            "团队或成员绑定已变化，请重新查看"
        );
        if result["duplicate"] == false
            && matches!(req.op, "invite" | "post" | "request" | "archive" | "close")
        {
            ensure!(
                result["group"]["expires_ms"]
                    .as_i64()
                    .is_some_and(|t| t > now()),
                "讨论已过期"
            );
        }
    }
    tx.commit()?;
    drop(gate);
    drop(enrollment);
    if write && result["duplicate"] == false {
        team::pulse(&db);
    }
    if !ids.is_empty() {
        task_io::discussion_notices(&root, &grant, &ids, &mut result);
    }
    Ok(result)
}

/// Delivery can lag a post. Revalidate the exact request, both seats,
/// the chair, the group deadline and the receiver's explicit cursor.
pub(crate) fn notice_current(
    db: &Store,
    grant: &str,
    id: &str,
    version: i64,
    role: &str,
    to: Peer,
) -> Result<bool> {
    if !storage::installed(&db.conn)? {
        return Ok(false);
    }
    let team = Roster::load(db)?;
    let Some(me) = team
        .eligible()
        .find(|p| !p.managed && p.role == role && p.address == to.to_string())
        .cloned()
    else {
        return Ok(false);
    };
    let scope = Scope {
        db,
        grant,
        team,
        actor: Some(to),
        me,
        at: now(),
    };
    let Some(group) = Group::find(&scope, id)? else {
        return Ok(false);
    };
    if !group.active(&scope) {
        return Ok(false);
    }
    group.outstanding(&scope, version)
}
