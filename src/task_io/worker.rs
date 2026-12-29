//! Event-driven task delivery. Startup and enrollment changes rediscover
//! projects. A team pulse can only wake an already verified subscription.
use super::notices;
use crate::{global::Profile, projects::Library};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, watch};

pub(super) fn pulse(root: &Path) {
    let dir = root.join(".hiai");
    if let Ok(file) = tempfile::NamedTempFile::new_in(&dir) {
        let _ = file.persist(dir.join("task.pulse"));
    }
}

type Projects = HashMap<PathBuf, (String, watch::Sender<()>)>;

#[derive(Default, Clone)]
pub(crate) struct Signals {
    registry: Arc<Notify>,
    subscriptions: Arc<Mutex<Projects>>,
}

impl Signals {
    pub(crate) fn refresh(&self) {
        self.registry.notify_one();
        if let Ok(subs) = self.subscriptions.lock() {
            for (_, signal) in subs.values() {
                signal.send_replace(());
            }
        }
    }

    pub(crate) fn changed(&self, event: &Path) {
        if event.ends_with(".hiai/team.pulse") || event.ends_with(".hiai/task.pulse") {
            if let Some(root) = event.parent().and_then(Path::parent)
                && let Ok(subs) = self.subscriptions.lock()
                && let Some((_, (_, signal))) = subs
                    .iter()
                    .find(|(dir, _)| crate::desktop_project::matches_root(dir, root))
            {
                signal.send_replace(());
            }
        } else if event.ends_with(".hiai/global-id")
            || event.ends_with(".hiai-user/projects")
            || event
                .parent()
                .is_some_and(|d| d.ends_with(".hiai-user/projects"))
        {
            self.registry.notify_one();
        }
    }

    pub(crate) fn start(self, library: Arc<Library>) {
        tokio::spawn(async move {
            loop {
                let lib = library.clone();
                let registered = tokio::task::spawn_blocking(move || {
                    let (grants, _) = Profile::discover()?.registrations()?;
                    Ok::<_, anyhow::Error>(
                        grants
                            .into_iter()
                            .filter_map(|g| {
                                lib.resolve(&g.id)
                                    .ok()
                                    .filter(|root| root == &g.root)
                                    .map(|root| (root, g.id))
                            })
                            .collect::<HashMap<_, _>>(),
                    )
                })
                .await;
                if let Ok(Ok(roots)) = registered
                    && let Ok(mut subs) = self.subscriptions.lock()
                {
                    subs.retain(|root, (id, _)| roots.get(root) == Some(id));
                    for (root, grant) in roots {
                        subs.entry(root.clone()).or_insert_with(|| {
                            let (tx, rx) = watch::channel(());
                            // A slow managed decision never blocks the native
                            // inbox worker or the daemon's other projects.
                            for managed in [false, true] {
                                tokio::spawn(project(
                                    library.clone(),
                                    root.clone(),
                                    grant.clone(),
                                    rx.clone(),
                                    managed,
                                ));
                            }
                            (grant, tx)
                        });
                    }
                }
                self.registry.notified().await;
            }
        });
    }
}

async fn project(
    lib: Arc<Library>,
    root: PathBuf,
    grant: String,
    mut rx: watch::Receiver<()>,
    managed: bool,
) {
    let mut failures = 0;
    loop {
        let (lib, root, grant) = (lib.clone(), root.clone(), grant.clone());
        let outcome = tokio::task::spawn_blocking(move || {
            if lib.resolve(&grant)? != root {
                return Ok(false);
            }
            if managed {
                // Only the managed module can claim a single-use permit.
                crate::task_managed::pump(&root)?;
                Ok(false)
            } else {
                notices::drain(&root, &grant, None)
            }
        })
        .await;
        let delay = match outcome {
            Ok(Ok(true)) => Some(Duration::from_millis(25)),
            Ok(Ok(false)) => None,
            _ if !managed && failures < 7 => {
                failures += 1;
                Some(Duration::from_millis(250 << failures))
            }
            _ => None,
        };
        let event = match delay {
            Some(wait) => tokio::time::timeout(wait, rx.changed()).await.ok(),
            None => Some(rx.changed().await),
        };
        match event {
            Some(Err(_)) => break,
            Some(Ok(_)) => failures = 0,
            None => (),
        }
    }
}
