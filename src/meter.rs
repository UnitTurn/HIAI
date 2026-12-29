//! Passive desktop metering and aggregate role participation. Communication
//! and inference are independent observations, scoped by the same assignment.
mod agy;
mod codex;
mod ledger;
mod prices;
mod report;
#[cfg(test)]
mod tests;
mod watch;
mod workload;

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
    after_seq: i64,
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

// An idle multi-root thread can fail the ordinary communication check.
// Preserve the metering-only lookup (including a typed denial) for the
// initial report pass. This cache never crosses a roster snapshot.
type InitialSources = std::collections::HashMap<String, Result<PathBuf>>;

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
        self.with_roster(None, |_, members| Ok(members))
    }

    // The final roster check and the communication aggregate must share
    // a read snapshot. Never keep this transaction open while ingesting logs.
    fn with_roster<T>(
        &self,
        sources: Option<&mut InitialSources>,
        read: impl FnOnce(&Store, Vec<Member>) -> Result<T>,
    ) -> Result<T> {
        self.validate()?;
        let db = Store::inspect(&self.root)?;
        let tx = db.conn.unchecked_transaction()?;
        let members = self.members(&db, sources)?;
        let result = read(&db, members)?;
        tx.commit()?;
        self.validate()?;
        Ok(result)
    }

    fn members(&self, db: &Store, mut sources: Option<&mut InitialSources>) -> Result<Vec<Member>> {
        if !team::present(&db.conn)? || team::raw_revision(db)?.is_none() {
            return Ok(vec![]);
        }
        let (spec, _) = team::require_active(db)?;
        let pins = native_roles::pins(&db.conn)?;
        let mut result = Vec::new();
        for role in spec.members {
            let Some(pin) = native_roles::matching(&pins, &role) else {
                continue;
            };
            let peer = pin.peer;
            if !matches!(peer.host, Host::Codex | Host::Agy) {
                continue;
            }
            let (after_seq, hooked): (i64, bool) = db.conn.query_row(
                "SELECT after_seq, EXISTS(SELECT 1 FROM peers
                   WHERE address=n.address AND host=?3 AND source='hook')
                 FROM hiai_native_roles n WHERE role=?1 AND address=?2",
                rusqlite::params![pin.role, peer.to_string(), peer.host.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let ancestor = |sources: Option<&mut InitialSources>| {
                let Some(cache) = sources else {
                    return codex::verified_ancestor(&self.root, peer);
                };
                let source = codex::verified_source(&self.root, peer).and_then(|(file, proof)| {
                    ensure!(proof.is_some(), "缺少多根项目归属");
                    Ok(file)
                });
                let valid = source.is_ok();
                cache.insert(role.role.clone(), source);
                valid
            };
            let registered = Uuid::parse_str(&pin.token).is_ok_and(|u| !u.is_nil())
                && pin.bound > 0
                && !team::managed(db, peer)?
                && hooked
                && (native_roles::validate_bound(&self.root, &db.conn, &role, peer).is_ok()
                    || (peer.host == Host::Codex && ancestor(sources.as_deref_mut())))
                && (peer.host != Host::Agy
                    || agy_membership(
                        db,
                        peer,
                        role.provision == crate::team_registry::Provision::Desktop,
                    )?);
            result.push(Member {
                role: role.role,
                title: role.title,
                peer,
                token: pin.token.clone(),
                bound: pin.bound,
                after_seq,
                registered,
            });
        }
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

// An aggregate already contains this source's counts. If the proof expires
// before publication, discard it instead of relabeling the same data exact.
fn confirm_sources(
    proofs: &[(Peer, [u8; 32])],
    verify: impl Fn(Peer) -> Option<[u8; 32]>,
) -> Result<()> {
    ensure!(
        proofs
            .iter()
            .all(|&(peer, proof)| verify(peer) == Some(proof)),
        "多根项目归属已变化，请刷新后再查看"
    );
    Ok(())
}

pub(crate) fn report(path: &Path, hours: Option<u64>) -> Result<Value> {
    ensure!(hours.is_none_or(|n| (1..=87600).contains(&n)), "时段无效");
    let scope = Scope::open(path)?;
    let mut sources = InitialSources::new();
    let roster = scope.with_roster(Some(&mut sources), |_, members| Ok(members))?;
    let clock = now();
    // A bad rate file must never hide usage or silently substitute a
    // different reference price than the user requested.
    let (rates, pricing_error) = match prices::Rates::load() {
        Ok(rates) => (rates, false),
        Err(_) => (prices::Rates::unpriced(), true),
    };
    let mut data = report::Report::new(clock, hours, &rates, &roster);
    let mut proofs = Vec::new();
    for member in &roster {
        let source = sources
            .remove(&member.role)
            .unwrap_or_else(|| member.source(&scope.root));
        let found = source.and_then(|source| {
            ledger::collect(&scope, member, &source, Some((data.span.from, clock)))
        });
        let coverage = match (&found, member.peer.host) {
            (
                Ok(ledger::Loaded {
                    proof: Some(proof), ..
                }),
                Host::Codex,
            ) => {
                proofs.push((member.peer, *proof));
                "bound_session"
            }
            (Ok(_), _) => "exact",
            (Err(error), Host::Codex) => match codex::coverage(error) {
                code @ ("membership_unverified" | "binding_conflict") => code,
                _ => "unavailable",
            },
            (Err(_), _) => "unavailable",
        };
        data.member(member, found.ok(), coverage)?;
    }
    let communication = scope.with_roster(None, |db, current| {
        ensure!(current == roster, "桌面角色已变化，请刷新后再查看");
        // A missing message counter cannot erase verified usage. Grant and
        // roster errors above always fail the entire report.
        Ok(workload::read(&db.conn, &current, data.span).ok())
    })?;
    let mut result = data.finish(communication)?;
    result["pricing_error"] = json!(pricing_error);
    result["sources"] = json!({"codex":"token_usage_record","agy":"completed_planner_step"});
    confirm_sources(&proofs, |peer| {
        codex::verified_source(&scope.root, peer)
            .ok()
            .and_then(|(_, proof)| proof)
    })?;
    Ok(result)
}
