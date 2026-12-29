//! Project-local, binding-scoped declarations. A capability is a routing
//! filter, never an identity, a host permission or a launch instruction.
mod matching;
mod storage;
#[cfg(test)]
mod tests;

use crate::{
    global::Profile,
    identity::Peer,
    projects::Library,
    store::{Store, now},
    tasks::{
        self,
        roster::{Pin, Roster},
    },
    team,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Selection {
    pub skills: Vec<String>,
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Card {
    skills: Vec<String>,
    capacity: Option<u8>,
    available: bool,
    summary: String,
    revision: u64,
}

fn safe(s: &str) -> bool {
    !s.chars().any(|c| {
        c.is_control()
            || matches!(c,'\u{00ad}'|'\u{061c}'|'\u{200b}'..='\u{200f}'|
        '\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')
    })
}

pub(crate) fn normalize(raw: &[String]) -> Result<Vec<String>> {
    ensure!(raw.len() <= 24, "每组最多 24 项技能");
    let mut skills = Vec::with_capacity(raw.len());
    for v in raw {
        let name = v.trim().to_ascii_lowercase();
        ensure!(
            safe(v) && (1..=48).contains(&name.chars().count()),
            "技能须为 1 到 48 个可见字符"
        );
        ensure!(!skills.contains(&name), "技能不能重复");
        skills.push(name);
    }
    Ok(skills)
}

impl Card {
    fn check(&self) -> Result<()> {
        ensure!(
            self.capacity.is_none_or(|v| (1..=64).contains(&v)),
            "容量为 1 到 64 或 null"
        );
        ensure!(
            safe(&self.summary) && self.summary.chars().count() <= 320,
            "能力说明须在 320 个可见字符以内"
        );
        ensure!(
            normalize(&self.skills)? == self.skills,
            "能力卡技能格式无效"
        );
        Ok(())
    }
}

struct Entry {
    pin: Pin,
    title: String,
    host: &'static str,
    eligible: bool,
    card: Card,
    version: u64,
    load: usize,
    reserved: usize,
}

pub(crate) struct Pool {
    entries: Vec<Entry>,
    actor: Pin,
}

fn one() -> usize {
    1
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    List {},
    Pick {
        skills: Vec<String>,
        #[serde(default = "one")]
        count: usize,
        #[serde(default)]
        exclude: Vec<String>,
    },
    Set {
        key: String,
        to: String,
        version: u64,
        skills: Vec<String>,
        capacity: Value,
        available: bool,
        #[serde(default)]
        summary: String,
    },
}

pub(crate) fn run(root: &Path, actor: Option<Peer>, request: Value) -> Result<Value> {
    let action: Action = serde_json::from_value(request.clone())
        .map_err(|_| anyhow::anyhow!("能力请求字段或类型无效，请检查操作及必填字段"))?;
    let write = matches!(action, Action::Set { .. });
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile
        .registered_id(&root)
        .context("能力发现只限已登记项目")?;
    let library = Library::new(None)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let enrollment = write.then(|| tasks::enrollment(&root)).transpose()?;
    let gate = write.then(|| team::gate(&root, false)).transpose()?;
    let db = if write {
        Store::open_registered(&root)?
    } else {
        Store::inspect(&root)?
    };
    let mode = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, mode)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let roster = Roster::load(&db)?;
    let who = roster.actor(&db, actor, None)?;
    let mut pool = Pool::load(&tx, &grant, &roster, &who, now())?;
    let mut duplicate = false;
    let mut required = Vec::new();
    let mut excluded = HashSet::new();
    let mut amount = 0;
    match action {
        Action::List {} => {}
        Action::Pick {
            skills,
            count,
            exclude,
        } => {
            required = normalize(&skills)?;
            ensure!(
                !required.is_empty() && (1..=8).contains(&count),
                "选人需要明确技能和 1 到 8 人"
            );
            amount = count;
            for role in exclude {
                let index = pool.index(&role)?;
                ensure!(excluded.insert(index), "排除名单重复");
            }
        }
        Action::Set {
            to,
            skills,
            capacity,
            available,
            summary,
            key,
            version,
        } => {
            ensure!(
                (1..=128).contains(&key.len())
                    && key.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':')
                    ),
                "能力操作键格式无效"
            );
            let capacity: Option<u8> =
                serde_json::from_value(capacity).context("容量应为正整数或 null")?;
            let index = pool.index(&to)?;
            let entry = &mut pool.entries[index];
            ensure!(entry.editable(&who), "只能为当前有权维护的桌面角色设置能力");
            let card = Card {
                skills: normalize(&skills)?,
                capacity,
                available,
                summary: summary.trim().to_owned(),
                revision: entry
                    .card
                    .revision
                    .checked_add(1)
                    .context("能力卡版本超出范围")?,
            };
            ensure!(safe(&summary), "能力说明不能包含控制字符");
            card.check()?;
            duplicate = storage::save(&tx, &grant, &who, entry, (&key, version), &request, card)?;
        }
    }
    let result = pool.view(&required, amount, &excluded, duplicate);
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    if write {
        ensure!(
            Roster::load(&db)? == roster,
            "团队配置已变化，请刷新后再操作"
        );
        roster.actor(&db, actor, None)?;
    }
    tx.commit()?;
    drop(gate);
    drop(enrollment);
    if write && !duplicate {
        team::pulse(&db);
    }
    Ok(result)
}

/// Discussion membership and the selected roster are written under the
/// caller's existing immediate transaction. No task slots are consumed.
pub(crate) fn invitees(
    db: &Store,
    grant: &str,
    actor: Option<Peer>,
    manual: &[String],
    skills: &[String],
    count: usize,
    exclude: &[Peer],
) -> Result<Vec<Peer>> {
    ensure!(!db.conn.is_autocommit(), "邀请选人必须在讨论事务内完成");
    ensure!(
        Library::new(None)?.resolve(grant)? == db.root,
        "项目登记已变化"
    );
    let team = Roster::load(db)?;
    let me = team.actor(db, actor, None)?;
    let pool = Pool::load(&db.conn, grant, &team, &me, now())?;
    let required = normalize(skills)?;
    ensure!(
        count <= 8 && manual.len() <= 8 - count && required.is_empty() == (count == 0),
        "请明确邀请人数、角色和所需技能"
    );
    let mut result = Vec::new();
    let mut used = HashSet::new();
    for (i, e) in pool.entries.iter().enumerate() {
        if exclude.iter().any(|p| e.pin.address == p.to_string()) {
            used.insert(i);
        }
    }
    for role in manual {
        let i = pool.index(role)?;
        let e = &pool.entries[i];
        ensure!(
            e.supported() && e.pin != me && used.insert(i),
            "不能邀请本人、非桌面角色或已在组内的成员"
        );
        e.admit(false)?;
        result.push(e.pin.address.parse()?);
    }
    if count > 0 {
        let candidates = pool.ranked(&required, &used);
        ensure!(
            candidates.len() >= count,
            "{}",
            pool.shortage(&required, count, &used)
        );
        for &i in &candidates[..count] {
            result.push(pool.entries[i].pin.address.parse()?);
        }
    }
    Ok(result)
}
