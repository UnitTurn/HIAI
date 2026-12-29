//! Metering is a consumer of filesystem events, never a producer of
//! HIAI messages or host invocations. This worker does not block recovery.
use super::{Member, Scope, global::Profile, ledger};
use crate::{
    codex_presence,
    identity::{Host, Peer},
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

#[derive(Default)]
struct Dirty {
    all: bool,
    index: bool,
    membership: bool,
    projects: BTreeSet<PathBuf>,
    sources: BTreeSet<PathBuf>,
}
#[derive(Default, Clone)]
pub(crate) struct Signals {
    dirty: Arc<Mutex<Dirty>>,
    changed: Arc<Notify>,
}

const MAX_HINTS: usize = 2048;
impl Signals {
    fn mark(&self, apply: impl FnOnce(&mut Dirty)) {
        if let Ok(mut pending) = self.dirty.lock() {
            if !pending.all {
                apply(&mut pending)
            }
            if pending.sources.len() + pending.projects.len() > MAX_HINTS {
                pending.all = true
            }
            self.changed.notify_one()
        }
    }
    pub fn refresh(&self) {
        self.mark(|d| d.all = true)
    }
    fn index_event(&self, path: &Path) {
        if codex_presence::meter_index_event(path) || path.ends_with("hooks.json") {
            self.mark(|d| {
                d.index = true;
                d.membership |= !path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("state_5.sqlite"));
            });
        }
    }
    pub fn project_event(&self, path: &Path) {
        if path.ends_with(".hiai-user/projects")
            || (path
                .parent()
                .is_some_and(|p| p.ends_with(".hiai-user/projects"))
                && (path.ends_with("grants.pulse")
                    || path.extension().is_some_and(|s| s == "json")))
            || path.ends_with(".hiai/global-id")
        {
            self.refresh()
        } else if path.ends_with(".hiai/team.pulse")
            && let Some(root) = path.parent().and_then(Path::parent)
        {
            self.mark(|d| {
                d.projects.insert(root.to_owned());
                d.membership = true;
            });
        }
    }
    pub fn start(self) {
        self.refresh();
        tokio::spawn(async move {
            let mut tracker = Tracker::new(self.clone());
            loop {
                self.changed.notified().await;
                // A fixed coalescing period affects only counter reads, never
                // the time of a host notification or receipt.
                tokio::time::sleep(Duration::from_millis(800)).await;
                let Ok(todo) = self.dirty.lock().map(|mut p| std::mem::take(&mut *p)) else {
                    break;
                };
                let job = tokio::task::spawn_blocking(move || {
                    tracker.process(todo);
                    tracker
                })
                .await;
                match job {
                    Ok(t) => tracker = t,
                    Err(_) => {
                        eprintln!("桌面计量暂不可用");
                        break;
                    }
                }
            }
        });
    }
}

// An ordinary chat update has no per-thread hint. Remember only the physical
// index fields needed to notice a different candidate, never an access proof.
#[derive(Clone, PartialEq, Eq)]
struct Indexed {
    path: PathBuf,
    identity: String,
    ancestor: Option<PathBuf>,
    origin: String,
}

impl Indexed {
    fn probe(root: &Path, peer: Peer) -> Option<Self> {
        let source = codex_presence::meter_source(root, peer).ok()?;
        Some(Self {
            identity: codex_presence::unique_file(&source.file).ok()?,
            path: source.file,
            ancestor: source.ancestor,
            origin: source.origin,
        })
    }
}

// Not a timer: the first index event past this fixed deadline rechecks a
// denial. Repeated unrelated writes must not extend the deadline.
const DENIAL_WINDOW: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct Candidate {
    root: PathBuf,
    peer: Peer,
    seen: Option<Indexed>,
    retry_at: Option<Instant>,
}

impl Candidate {
    fn observed(
        root: &Path,
        peer: Peer,
        seen: Option<Indexed>,
        failure: Option<&str>,
        now: Instant,
    ) -> Self {
        let retry_at = match failure {
            Some("membership_unverified" | "binding_conflict")
                if seen.as_ref().is_some_and(|s| s.ancestor.is_some()) =>
            {
                Some(now + DENIAL_WINDOW)
            }
            // A busy database or other transient error gets another chance
            // on the next event. Missing files become visible via probe().
            Some(_) => Some(now),
            None => None,
        };
        Self {
            root: root.to_owned(),
            peer,
            seen,
            retry_at,
        }
    }

    fn schedule(&self, todo: &mut Dirty, next: Option<Indexed>, now: Instant) {
        if self.seen != next
            || next.as_ref().is_some_and(|hint| {
                (todo.membership && hint.ancestor.is_some())
                    || self.retry_at.is_some_and(|deadline| now >= deadline)
            })
        {
            todo.projects.insert(self.root.clone());
        }
    }
}

struct Tracker {
    records: BTreeMap<PathBuf, (Scope, Member)>,
    // Also retain eligible *candidates* without a source, so an exact
    // desktop assignment arriving later can activate a dormant role.
    codex: Vec<Candidate>,
    watcher: Option<RecommendedWatcher>,
}

impl Tracker {
    fn new(signal: Signals) -> Self {
        let base = codex_presence::meter_watch_dir();
        let home = base.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                match event {
                    Ok(e) if !matches!(e.kind, EventKind::Access(_)) => {
                        // Lookup only prevalidated source paths in our own map.
                        // A notification cannot supply a new source to open.
                        for p in e.paths {
                            if home.as_ref().is_some_and(|dir| {
                                p.parent().is_some_and(|parent| {
                                    crate::desktop_project::matches_root(dir, parent)
                                })
                            }) {
                                signal.index_event(&p);
                                continue;
                            }
                            signal.mark(|d| {
                                d.sources.insert(p);
                            });
                        }
                    }
                    Err(_) => signal.refresh(),
                    _ => (),
                }
            })
            .ok();
        if let (Some(watcher), Some(base)) = (&mut watcher, base) {
            let _ = watcher.watch(&base, RecursiveMode::NonRecursive);
        }
        Self {
            records: BTreeMap::new(),
            codex: Vec::new(),
            watcher,
        }
    }

    fn process(&mut self, mut todo: Dirty) {
        // Chat index updates are frequent. Probe only indexed candidate IDs,
        // without rediscovering unrelated projects or reading their logs.
        if !todo.all && (todo.index || todo.membership) {
            for candidate in &self.codex {
                let next = Indexed::probe(&candidate.root, candidate.peer);
                candidate.schedule(&mut todo, next, Instant::now());
            }
        }
        let mut changed = BTreeSet::new();
        if todo.all || !todo.projects.is_empty() {
            let Ok((registrations, _)) = Profile::discover().and_then(|p| p.registrations()) else {
                return;
            };
            let mut current = BTreeMap::new();
            let mut candidates = Vec::new();
            for grant in registrations {
                if !todo.all
                    && !todo
                        .projects
                        .iter()
                        .any(|p| crate::desktop_project::matches_root(&grant.root, p))
                {
                    candidates.extend(
                        self.codex
                            .iter()
                            .filter(|item| item.root == grant.root)
                            .cloned(),
                    );
                    for (path, (scope, member)) in &self.records {
                        if scope.grant == grant.id && scope.root == grant.root {
                            current.insert(path.clone(), (scope.clone(), member.clone()));
                        }
                    }
                    continue;
                }
                let scope = Scope {
                    grant: grant.id,
                    root: grant.root,
                };
                let mut initial = super::InitialSources::new();
                let Ok(members) = scope.with_roster(Some(&mut initial), |_, members| Ok(members))
                else {
                    // A failed roster snapshot removes its watches. Keep the
                    // IDs only as retry hints, never as eligible records.
                    candidates.extend(
                        self.codex
                            .iter()
                            .filter(|item| item.root == scope.root)
                            .cloned()
                            .map(|mut item| {
                                item.retry_at = Some(Instant::now());
                                item
                            }),
                    );
                    continue;
                };
                for m in members {
                    let preflight = initial.remove(&m.role);
                    let eligible = m.registered || preflight.is_some();
                    let source = preflight.unwrap_or_else(|| m.source(&scope.root));
                    if m.peer.host == Host::Codex {
                        let seen = if eligible {
                            Indexed::probe(&scope.root, m.peer)
                        } else {
                            None
                        };
                        let mut candidate = Candidate::observed(
                            &scope.root,
                            m.peer,
                            seen,
                            source.as_ref().err().map(super::codex::coverage),
                            Instant::now(),
                        );
                        // A replacement between the two lookups must not pin
                        // an old watch to a new path until the next restart.
                        if let Ok(file) = &source
                            && candidate.seen.as_ref().map(|s| &s.path) != Some(file)
                        {
                            candidate.retry_at = Some(Instant::now());
                            candidates.push(candidate);
                            continue;
                        }
                        candidates.push(candidate);
                    }
                    let Ok(file) = source else { continue };
                    if !todo.all && !self.records.contains_key(&file) {
                        changed.insert(scope.root.clone());
                    }
                    todo.sources.insert(file.clone());
                    current.insert(file, (scope.clone(), m));
                }
            }
            self.codex = candidates;
            for (path, (old, _)) in &self.records {
                if !current.contains_key(path) {
                    changed.insert(old.root.clone());
                }
            }
            if let Some(watch) = &mut self.watcher {
                for p in self.records.keys().filter(|p| !current.contains_key(*p)) {
                    let _ = watch.unwatch(p);
                }
                for p in current.keys().filter(|p| !self.records.contains_key(*p)) {
                    let _ = watch.watch(p, RecursiveMode::NonRecursive);
                }
            }
            self.records = current;
        }
        for (path, (scope, member)) in &self.records {
            if !todo.sources.contains(path)
                && !todo
                    .sources
                    .iter()
                    .any(|p| crate::desktop_project::matches_root(p, path))
            {
                continue;
            }
            // collect revalidates the roster and source before opening it.
            if ledger::collect(scope, member, path, None).is_ok_and(|v| v.changed) {
                changed.insert(scope.root.clone());
            }
        }
        for root in changed {
            if Scope::open(&root).is_ok() {
                let dir = root.join(".hiai");
                if let Ok(tmp) = tempfile::NamedTempFile::new_in(&dir) {
                    let _ = tmp.persist(dir.join("usage.pulse"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint() -> Indexed {
        Indexed {
            path: "fixture/rollout".into(),
            identity: "first".into(),
            ancestor: Some("workspace".into()),
            origin: "user".into(),
        }
    }

    fn candidate(failure: Option<&str>, at: Instant) -> Candidate {
        Candidate::observed(
            Path::new("workspace/fixture"),
            Peer {
                host: Host::Codex,
                id: uuid::Uuid::new_v4(),
            },
            Some(hint()),
            failure,
            at,
        )
    }

    // Exercise the real coalescing flags and project scheduling decision,
    // without a live watcher, profile, thread index or wall-clock sleep.
    fn rescan(c: &Candidate, next: Option<Indexed>, now: Instant, event: &str) -> bool {
        let signal = Signals::default();
        let path = Path::new(event);
        signal.index_event(path);
        signal.project_event(path);
        let mut todo = signal.dirty.lock().unwrap();
        if !todo.all && (todo.index || todo.membership) {
            c.schedule(&mut todo, next, now);
        }
        todo.all || todo.projects.contains(&c.root)
    }

    #[test]
    fn ordinary_chat_writes_do_not_rescan_or_extend_a_denial() {
        let start = Instant::now();
        for reason in ["membership_unverified", "binding_conflict"] {
            let c = candidate(Some(reason), start);
            for tick in 1..=18 {
                let now = start + Duration::from_millis(tick * 800);
                for event in [
                    "state_5.sqlite",
                    "state_5.sqlite-wal",
                    "state_5.sqlite-journal",
                ] {
                    assert!(
                        !rescan(&c, Some(hint()), now, event),
                        "{reason} {event} {tick}"
                    );
                }
            }
            assert!(rescan(
                &c,
                Some(hint()),
                start + DENIAL_WINDOW,
                "state_5.sqlite-wal"
            ));
        }
    }

    #[test]
    fn physical_changes_bypass_denials_and_refresh_existing_watches() {
        let now = Instant::now();
        for state in [Some("membership_unverified"), None] {
            let c = candidate(state, now);
            for changed in [
                Some(Indexed {
                    path: "fixture/replacement".into(),
                    ..hint()
                }),
                Some(Indexed {
                    identity: "second".into(),
                    ..hint()
                }),
                Some(Indexed {
                    ancestor: None,
                    ..hint()
                }),
                Some(Indexed {
                    ancestor: Some("other".into()),
                    ..hint()
                }),
                Some(Indexed {
                    origin: "agent_created_thread".into(),
                    ..hint()
                }),
                None,
            ] {
                assert!(rescan(&c, changed, now, "state_5.sqlite"));
            }
        }
    }

    #[test]
    fn evidence_changes_and_transient_failures_retry_on_the_next_event() {
        let now = Instant::now();
        let c = candidate(Some("binding_conflict"), now);
        for event in [
            ".codex-global-state.sqlite",
            ".codex-global-state.sqlite-wal",
            "hooks.json",
            "workspace/fixture/.hiai/team.pulse",
            "other/.hiai/team.pulse",
            "other/.hiai/global-id",
            ".hiai-user/projects/grants.pulse",
        ] {
            assert!(rescan(&c, Some(hint()), now, event), "{event}");
        }
        let transient = candidate(Some("unavailable"), now);
        assert!(rescan(&transient, Some(hint()), now, "state_5.sqlite-wal"));
        let available = candidate(None, now);
        assert!(!rescan(
            &available,
            Some(hint()),
            now + DENIAL_WINDOW,
            "state_5.sqlite"
        ));
        assert!(rescan(&available, Some(hint()), now, "hooks.json"));
    }
}
