//! Lifecycle of the paired management and anonymous listeners and local watchers.
use super::{Panel, board, invalidate, site};
use crate::{projects::Library, store::Store};
use anyhow::{Result, ensure};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, Semaphore, watch};
use uuid::Uuid;

pub(super) struct Directories {
    watcher: RecommendedWatcher,
    active: HashSet<PathBuf>,
    writers: Option<Arc<Mutex<HashSet<Uuid>>>>,
}

impl Directories {
    pub(super) fn sync(&mut self, mut paths: HashSet<PathBuf>) -> usize {
        // The registry watcher normally moves down to the grants directory
        // after first enrollment. Keep its already validated private parent
        // for health.json replacements, only in a management process.
        if self.writers.is_some()
            && let Some(parent) = paths
                .iter()
                .find(|p| p.ends_with(".hiai-user/projects"))
                .and_then(|p| p.parent())
                .map(Path::to_owned)
        {
            paths.insert(parent);
        }
        // Watch only the existing host lock directory. A change is a hint
        // to refresh, never proof that the thread belongs to this project.
        if let Some(writers) = &self.writers
            && let Some(dir) = crate::codex_presence::writer_directory()
        {
            let mut ids = HashSet::new();
            for path in paths.iter().filter(|p| p.ends_with(".hiai")) {
                if let Some(root) = path.parent()
                    && let Ok(db) = Store::inspect(root)
                    && let Ok(pins) = crate::native_roles::pins(&db.conn)
                {
                    ids.extend(
                        pins.into_iter()
                            .filter(|p| p.peer.host == crate::identity::Host::Codex)
                            .map(|p| p.peer.id),
                    );
                }
            }
            if !ids.is_empty() {
                paths.insert(dir);
            }
            if let Ok(mut previous) = writers.lock() {
                *previous = ids;
            }
        }
        for old in self.active.difference(&paths) {
            let _ = self.watcher.unwatch(old);
        }
        let mut failed = 0;
        self.active = paths
            .into_iter()
            .filter(|p| {
                let ok = self.active.contains(p)
                    || self.watcher.watch(p, RecursiveMode::NonRecursive).is_ok();
                if !ok {
                    failed += 1
                }
                ok
            })
            .collect();
        failed
    }
}

fn open(url: &str) -> Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("rundll32.exe");
        c.arg("url.dll,FileProtocolHandler")
            .creation_flags(0x08000000);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(url).spawn()?;
    Ok(())
}

pub fn serve(root: Option<&Path>, port: u16, launch: bool) -> Result<Value> {
    serve_local(root, port, launch, false, None, None)
}

/// A standalone background server has no management listener or credential.
pub fn serve_board(port: u16, launch: bool, key: Option<String>, fps: Option<u8>) -> Result<Value> {
    ensure!(
        fps.is_none_or(|value| (1..=120).contains(&value)),
        "看板帧率应在 1 到 120 之间"
    );
    if let Some(key) = &key {
        ensure!(
            port != 0
                && (32..=128).contains(&key.len())
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "无效的只读看板凭据"
        );
    }
    serve_local(None, port, launch, true, key, fps)
}

fn serve_local(
    root: Option<&Path>,
    port: u16,
    launch: bool,
    board_only: bool,
    key: Option<String>,
    fps: Option<u8>,
) -> Result<Value> {
    let monitor_global = !board_only && root.is_none();
    let daemon_changed = Arc::new(Notify::new());
    let daemon_signal = daemon_changed.clone();
    let recovery = crate::recovery::Signals::default();
    let recovery_signal = recovery.clone();
    let health_changed = Arc::new(Notify::new());
    let health_signal = health_changed.clone();
    let library = Arc::new(Library::new(root)?);
    let (events, _) = watch::channel(false);
    let tx = events.clone();
    let (meter_updates, _) = watch::channel(());
    let meter_signal = meter_updates.clone();
    let (health_updates, _) = watch::channel(());
    let view_signal = health_updates.clone();
    let writers = (!board_only).then(|| Arc::new(Mutex::new(HashSet::<Uuid>::new())));
    let subscribed = writers.clone();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|e| {
            // Unlike health.pulse (configuration), the committed state also
            // changes on a quiet hour and on closure. Never wake the scanner.
            if !board_only
                && !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths
                    .iter()
                    .any(|p| p.ends_with(".hiai-user/health.json"))
            {
                view_signal.send_replace(());
            }
            if !board_only
                && !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| p.ends_with(".hiai/usage.pulse"))
            {
                meter_signal.send_replace(());
            }
            if monitor_global && !matches!(e.kind, notify::EventKind::Access(_)) {
                for path in &e.paths {
                    recovery_signal.changed(path);
                    if path.ends_with("daemon.pulse") {
                        daemon_signal.notify_one();
                    }
                }
            }
            if monitor_global
                && !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| {
                    p.ends_with(".hiai-user/projects/health.pulse")
                        || p.ends_with(".hiai-user/health.pulse")
                })
            {
                health_signal.notify_one();
            }
            !matches!(e.kind, notify::EventKind::Access(_))
                && e.paths.iter().any(|p| {
                    p.ends_with("team.pulse")
                        || (monitor_global && p.ends_with("daemon.pulse"))
                        || p.ends_with("traffic.pulse")
                        || (p.extension().is_some_and(|s| s == "lock")
                            && p.parent()
                                .is_some_and(|d| d.ends_with("thread-writer-locks"))
                            && p.file_stem()
                                .and_then(|s| s.to_str())
                                .and_then(|s| Uuid::parse_str(s).ok())
                                .is_some_and(|id| {
                                    subscribed.as_ref().is_some_and(|l| {
                                        l.lock().is_ok_and(|set| set.contains(&id))
                                    })
                                }))
                        || p.ends_with("team.toml")
                        || p.ends_with("global-id")
                        || p.ends_with(".hiai-user/projects")
                        || ((p.ends_with("grants.pulse")
                            || p.extension().is_some_and(|ext| ext == "json"))
                            && p.parent()
                                .is_some_and(|d| d.ends_with(".hiai-user/projects")))
                })
        }) {
            invalidate(&tx);
        }
    })?;
    let mut directories = Directories {
        watcher,
        active: HashSet::new(),
        writers,
    };
    directories.sync(library.watch_paths()?);
    if board_only && directories.active.is_empty() {
        eprintln!("尚无可监听的项目目录。首次登记团队后请重新启动看板。");
    }
    let directories = Arc::new(Mutex::new(directories));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async move {
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let host = listener.local_addr()?.to_string();
            let extra = if board_only {
                None
            } else {
                Some(tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?)
            };
            let board_host = extra
                .as_ref()
                .unwrap_or(&listener)
                .local_addr()?
                .to_string();
            if monitor_global && let Some(board) = extra.as_ref() {
                let ports = crate::health::Ports {
                    ui: listener.local_addr()?.port(),
                    board: board.local_addr()?.port(),
                };
                let recheck = health_changed.clone();
                let change = daemon_changed.clone();
                let resume = recovery.clone();
                tokio::spawn(async move {
                    let mut registration = None;
                    let mut last_owner = None;
                    loop {
                        let owned = crate::daemon::running();
                        if owned && registration.is_none() {
                            registration = crate::daemon::advertise(ports).ok();
                        } else if !owned {
                            registration = None;
                        }
                        if last_owner.is_some_and(|last| last != owned) {
                            recheck.notify_one();
                            if !owned {
                                resume.refresh();
                            }
                        }
                        last_owner = Some(owned);
                        change.notified().await;
                    }
                });
                let watched = Arc::downgrade(&directories);
                let scoped = library.clone();
                recovery.start(library.clone(), move || {
                    if let Some(dirs) = watched.upgrade()
                        && let Ok(mut dirs) = dirs.lock()
                        && let Ok(paths) = scoped.watch_paths()
                    {
                        dirs.sync(paths);
                    }
                });
                crate::health::start(ports, health_changed);
            }
            let board_key = key.unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            let board_url = format!("http://{board_host}/#{board_key}");
            let board = board::site(
                board_host,
                &board_key,
                extra.as_ref().map(|_| format!("http://{host}")),
                library.clone(),
                directories.clone(),
                events.subscribe(),
                fps,
            );
            let done = Arc::new(Notify::new());
            let mut companion = None;
            let (url, router) = if let Some(second) = extra {
                let mut shutdown = events.subscribe();
                companion = Some(tokio::spawn(async move {
                    axum::serve(second, board)
                        .with_graceful_shutdown(async move {
                            let _ = shutdown.wait_for(|closed| *closed).await;
                        })
                        .await
                }));
                let key = Uuid::new_v4().simple().to_string();
                let url = format!("http://{host}/#{key}");
                let panel = Panel {
                    library,
                    meter_updates,
                    health_updates,
                    daemon: monitor_global.then_some(daemon_changed),
                    host,
                    board_url,
                    auth: format!("Bearer {key}"),
                    picker: Arc::new(Semaphore::new(1)),
                    directories,
                    events: events.clone(),
                    stop: done.clone(),
                };
                (url, site(panel))
            } else {
                (board_url, board)
            };
            let signal = done.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                signal.notify_one()
            });
            println!("{url}");
            std::io::stdout().flush()?;
            if launch && open(&url).is_err() {
                eprintln!("请在本机浏览器打开上方地址。")
            }
            let end = events.clone();
            let result = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    done.notified().await;
                    end.send_replace(true);
                })
                .await;
            // Also end the paired board if the management listener fails.
            events.send_replace(true);
            if let Some(task) = companion {
                task.await??;
            }
            result?;
            Ok(json!({"closed":true}))
        })
}
