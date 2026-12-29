//! Passive desktop metering. The only join to a mailbox is the currently
//! authorized role binding. A communication is not proof of inference, and
//! an inference in the same thread is not necessarily caused by HIAI.
mod agy;
mod codex;
mod ledger;
mod prices;
mod report;
#[cfg(test)]
mod tests;
mod watch;

use crate::{
    global::{self, Profile},
    identity::{Host, Peer},
    native_roles,
    projects::Library,
    routing,
    store::{Store, now},
    team,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) use watch::Signals;
const MAX_SAFE: u64 = 9_007_199_254_740_991;
const UNKNOWN_CODEX: &str = "codex-unrecognized";
fn model_ok(model: &str) -> bool {
    (1..=100).contains(&model.len())
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'-' | b'_'))
}

fn utc_ms(s: &str) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(s)
        .ok()?
        .timestamp_millis();
    (at > 0).then_some(at)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Sample {
    key: String,
    at_ms: i64,
    model: String,
    input: u64,
    cached: Option<u64>,
    output: u64,
    reasoning: Option<u64>,
    turn: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Reading {
    Skip,
    Invalid,
    Sample(Sample),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Member {
    role: String,
    title: String,
    peer: Peer,
    token: String,
    bound: i64,
    registered: bool,
}

impl Member {
    fn source(&self, root: &Path) -> Result<PathBuf> {
        ensure!(self.registered, "没有可核对的桌面登记");
        match self.peer.host {
            Host::Codex => codex::path(root, self.peer),
            Host::Agy => agy::path(root, self.peer),
            _ => anyhow::bail!("不支持此宿主"),
        }
    }
    fn parse(&self, line: &[u8]) -> Reading {
        match self.peer.host {
            Host::Codex => codex::parse(self.peer, line),
            Host::Agy => agy::parse(self.peer, line),
            _ => Reading::Skip,
        }
    }
    fn namespace(&self, grant: &str) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!(
                "hiai-meter-1/{grant}/{}/{}/{}",
                self.peer, self.token, self.bound
            ))
        )
    }
}

#[derive(Clone)]
struct Scope {
    root: PathBuf,
    grant: String,
}

impl Scope {
    fn open(path: &Path) -> Result<Self> {
        let profile = Profile::discover()?;
        let root = profile.checked_root(path)?;
        let grant = profile
            .registered_id(&root)
            .context("仅限已登记的 HIAI 项目")?;
        let s = Self { root, grant };
        s.validate()?;
        Ok(s)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            Library::new(None)?.resolve(&self.grant)? == self.root,
            "项目登记已变化"
        );
        Ok(())
    }
    fn roster(&self) -> Result<Vec<Member>> {
        self.validate()?;
        let db = Store::inspect(&self.root)?;
        let tx = db.conn.unchecked_transaction()?;
        if !team::present(&db.conn)? || team::raw_revision(&db)?.is_none() {
            return Ok(vec![]);
        }
        let (spec, _) = team::require_active(&db)?;
        let pins = native_roles::pins(&tx)?;
        let mut result = Vec::new();
        for role in spec.members {
            let Some(pin) = native_roles::matching(&pins, &role) else {
                continue;
            };
            let peer = pin.peer;
            if !matches!(peer.host, Host::Codex | Host::Agy) {
                continue;
            }
            let registered = Uuid::parse_str(&pin.token).is_ok_and(|u| !u.is_nil())
                && pin.bound > 0
                && !team::managed(&db, peer)?
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM peers
                    WHERE address=? AND host=? AND source='hook')",
                    [peer.to_string(), peer.host.as_str().to_owned()],
                    |r| r.get::<_, bool>(0),
                )?
                && native_roles::validate_bound(&self.root, &tx, &role, peer).is_ok()
                && (peer.host != Host::Agy
                    || agy_membership(
                        &db,
                        peer,
                        role.provision == crate::team_registry::Provision::Desktop,
                    )?);
            result.push(Member {
                role: role.role,
                title: role.title,
                peer,
                token: pin.token.clone(),
                bound: pin.bound,
                registered,
            });
        }
        tx.commit()?;
        self.validate()?;
        Ok(result)
    }
    fn directory(&self) -> Result<PathBuf> {
        let p = Profile::discover()?;
        let state = routing::local_root(p.user_files()).context("用户目录无效")?;
        let dir = state.join("desktop-usage");
        global::check_existing(&dir, true)?;
        if !dir.try_exists()? {
            match fs::create_dir(&dir) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        }
        routing::local_root(&dir).context("计量目录不可用")
    }
}

// A desktop-provisioned AGY role must keep the original project association.
// Existing, manually bound native sessions are scoped by the project hook
// and current assignment. A stale association never falls back to that mode.
fn agy_membership(db: &Store, peer: Peer, desktop: bool) -> Result<bool> {
    let present: bool = db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
        WHERE name='hiai_desktop_membership' AND type='table')",
        [],
        |r| r.get(0),
    )?;
    if !present {
        return Ok(!desktop);
    }
    let bound: bool = db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_desktop_membership WHERE address=?)",
        [peer.to_string()],
        |r| r.get(0),
    )?;
    Ok((!bound && !desktop) || crate::desktop::association(db, peer)?.is_some())
}

pub(crate) fn report(path: &Path, hours: Option<u64>) -> Result<Value> {
    ensure!(hours.is_none_or(|n| (1..=87600).contains(&n)), "时段无效");
    let scope = Scope::open(path)?;
    let roster = scope.roster()?;
    let clock = now();
    // A bad rate file must never hide usage or silently substitute a
    // different reference price than the user requested.
    let (rates, pricing_error) = match prices::Rates::load() {
        Ok(rates) => (rates, false),
        Err(_) => (prices::Rates::unpriced(), true),
    };
    let mut data = report::Report::new(clock, hours, &rates);
    for member in &roster {
        let found = member
            .source(&scope.root)
            .and_then(|source| ledger::collect(&scope, member, &source, Some((data.after, clock))));
        data.member(member, found.ok())?;
    }
    ensure!(scope.roster()? == roster, "桌面角色已变化，请刷新后再查看");
    let mut result = data.finish()?;
    result["pricing_error"] = json!(pricing_error);
    result["sources"] = json!({"codex":"token_usage_record","agy":"completed_planner_step"});
    Ok(result)
}
