//! Metering is a consumer of filesystem events, never a producer of
//! HIAI messages or host invocations. This worker does not block recovery.
use super::{Member, Scope, global::Profile, ledger};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Dirty {
    all: bool,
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

struct Tracker {
    records: BTreeMap<PathBuf, (Scope, Member)>,
    watcher: Option<RecommendedWatcher>,
}

impl Tracker {
    fn new(signal: Signals) -> Self {
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            match event {
                Ok(e) if !matches!(e.kind, EventKind::Access(_)) => {
                    // Lookup only prevalidated source paths in our own map.
                    // A notification cannot supply a new source to open.
                    for p in e.paths {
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
        Self {
            records: BTreeMap::new(),
            watcher,
        }
    }

    fn process(&mut self, mut todo: Dirty) {
        if todo.all || !todo.projects.is_empty() {
            let Ok((registrations, _)) = Profile::discover().and_then(|p| p.registrations()) else {
                return;
            };
            let mut current = BTreeMap::new();
            for grant in registrations {
                if !todo.all
                    && !todo
                        .projects
                        .iter()
                        .any(|p| crate::desktop_project::matches_root(&grant.root, p))
                {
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
                let Ok(members) = scope.roster() else {
                    continue;
                };
                for m in members {
                    let Ok(file) = m.source(&scope.root) else {
                        continue;
                    };
                    todo.sources.insert(file.clone());
                    current.insert(file, (scope.clone(), m));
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
        let mut changed = BTreeSet::new();
        for (path, (scope, member)) in &self.records {
            if !todo.sources.contains(path)
                && !todo
                    .sources
                    .iter()
                    .any(|p| crate::desktop_project::matches_root(p, path))
            {
                continue;
            }
            if !scope.roster().is_ok_and(|list| list.contains(member))
                || member.source(&scope.root).ok().as_ref() != Some(path)
            {
                continue;
            }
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
