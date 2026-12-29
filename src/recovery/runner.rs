//! One parked task per enrolled project. A filesystem notification wakes
//! just that project. With no pending deadlines there is no periodic scan.
use super::drain;
use crate::{global::Profile, projects::Library};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, watch};

type Subscriptions = HashMap<PathBuf, (String, watch::Sender<()>)>;

#[derive(Clone, Default)]
pub(crate) struct Signals {
    registry: Arc<Notify>,
    subs: Arc<Mutex<Subscriptions>>,
}

impl Signals {
    pub(crate) fn refresh(&self) {
        self.registry.notify_one();
        if let Ok(subs) = self.subs.lock() {
            for (_, tx) in subs.values() {
                tx.send_replace(());
            }
        }
    }

    pub(crate) fn changed(&self, path: &Path) {
        if path.ends_with(".hiai/recovery.pulse") {
            if let Ok(subs) = self.subs.lock() {
                if let Some((_, tx)) = path
                    .parent()
                    .and_then(Path::parent)
                    .and_then(|p| subs.get(p))
                {
                    tx.send_replace(());
                } else {
                    // A watcher may use a differently normalized native path.
                    // Treat it as a hint only, never open a path from an event.
                    for (_, tx) in subs.values() {
                        tx.send_replace(());
                    }
                }
            }
        } else if path.ends_with("global-id")
            || path.ends_with(".hiai-user/projects")
            || (path
                .parent()
                .is_some_and(|d| d.ends_with(".hiai-user/projects"))
                && (path.ends_with("grants.pulse")
                    || path.extension().is_some_and(|e| e == "json")))
        {
            self.registry.notify_one();
        }
    }

    pub(crate) fn start(self, library: Arc<Library>, refresh: impl Fn() + Send + Sync + 'static) {
        self.start_inner(library, refresh, false);
    }

    pub(crate) fn start_daemon(
        self,
        library: Arc<Library>,
        refresh: impl Fn() + Send + Sync + 'static,
    ) {
        self.start_inner(library, refresh, true);
    }

    fn start_inner(
        self,
        library: Arc<Library>,
        refresh: impl Fn() + Send + Sync + 'static,
        daemon: bool,
    ) {
        let refresh = Arc::new(refresh);
        tokio::spawn(async move {
            let mut first = true;
            loop {
                let lib = library.clone();
                let refresh = refresh.clone();
                let registered = tokio::task::spawn_blocking(move || {
                    if !first {
                        refresh()
                    }
                    let (rows, _) = Profile::discover()?.registrations()?;
                    Ok::<_, anyhow::Error>(
                        rows.into_iter()
                            .filter_map(|g| lib.resolve(&g.id).ok().map(|root| (root, g.id)))
                            .collect::<HashMap<_, _>>(),
                    )
                })
                .await;
                first = false;
                if let Ok(Ok(roots)) = registered
                    && let Ok(mut subs) = self.subs.lock()
                {
                    subs.retain(|root, (id, _)| roots.get(root) == Some(id));
                    for (root, id) in roots {
                        subs.entry(root.clone()).or_insert_with(|| {
                            let (tx, rx) = watch::channel(());
                            tokio::spawn(project(library.clone(), root, id.clone(), rx, daemon));
                            (id, tx)
                        });
                    }
                }
                self.registry.notified().await;
            }
        });
    }
}

async fn project(
    library: Arc<Library>,
    root: PathBuf,
    id: String,
    mut rx: watch::Receiver<()>,
    daemon: bool,
) {
    let mut busy = 0u32;
    loop {
        let (lib, root, id) = (library.clone(), root.clone(), id.clone());
        let result = tokio::task::spawn_blocking(move || {
            if !daemon && crate::daemon::running() {
                Ok(None)
            } else {
                drain(&lib, &id, &root)
            }
        })
        .await;
        let delay = match result {
            Ok(Ok(next)) => {
                busy = 0;
                next
            }
            // Cap the delay, not the number of waits for a local lock.
            // A lock does not consume a host retry or require a new message.
            ref failure
                if busy < 7 || matches!(failure, Ok(Err(error)) if super::contended(error)) =>
            {
                busy = (busy + 1).min(7);
                Some(Duration::from_millis(250_u64 << busy))
            }
            _ => {
                eprintln!("HIAI 推送恢复暂不可用，保留原消息等待下次事件");
                None
            }
        };
        let event = match delay {
            Some(wait) => tokio::time::timeout(wait, rx.changed()).await.ok(),
            None => Some(rx.changed().await),
        };
        if matches!(event, Some(Err(_))) {
            break;
        }
        if event.is_some() {
            busy = 0;
        }
    }
}
