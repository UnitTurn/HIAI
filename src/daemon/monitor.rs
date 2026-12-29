//! The worker needs no web runtime, management token, browser or HTTP port.
use super::state::Dir;
use crate::{global::Profile, health, projects::Library, recovery};
use anyhow::{Context, Result, ensure};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;
use uuid::Uuid;

struct Monitor {
    watcher: RecommendedWatcher,
    paths: HashSet<PathBuf>,
}
impl Monitor {
    fn sync(&mut self, library: &Library, dir: &Dir) -> Result<()> {
        let grants = Profile::discover()?.grants();
        let mut wanted = HashSet::from([dir.0.clone(), grants.clone()]);
        for path in library.watch_paths()? {
            if path.ends_with(".hiai") {
                wanted.insert(path);
            }
        }
        for stale in self.paths.difference(&wanted) {
            let _ = self.watcher.unwatch(stale);
        }
        let mut active = HashSet::new();
        for path in wanted {
            if self.paths.contains(&path)
                || self
                    .watcher
                    .watch(&path, RecursiveMode::NonRecursive)
                    .is_ok()
            {
                active.insert(path);
            } else if path == dir.0 || path == grants {
                anyhow::bail!("无法监听后台控制目录或项目登记")
            } else {
                eprintln!("一个已登记项目暂时无法监听");
            }
        }
        self.paths = active;
        Ok(())
    }
}

pub(super) fn run(generation: Uuid) -> Result<()> {
    let dir = Dir::existing()?;
    let active = dir.lock("worker.lock")?;
    let mut report = dir.report()?.context("后台缺少启动记录")?;
    ensure!(
        report.generation == generation
            && report.worker.is_none()
            && dir.wanted(generation)?
            && dir.held("supervisor.lock")?,
        "后台启动记录无效"
    );
    let library = Arc::new(Library::new(None)?);
    let recovery = recovery::Signals::default();
    let config = Arc::new(Notify::new());
    let activity = Arc::new(Notify::new());
    let control = Arc::new(Notify::new());
    let meter = crate::meter::Signals::default();
    let counter = meter.clone();
    let tasks = crate::task_io::Signals::default();
    let task_events = tasks.clone();
    let (push, health, traffic, stop) = (
        recovery.clone(),
        config.clone(),
        activity.clone(),
        control.clone(),
    );
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(e) = event else {
            counter.refresh();
            task_events.refresh();
            stop.notify_one();
            push.refresh();
            health.notify_one();
            traffic.notify_one();
            return;
        };
        if matches!(e.kind, notify::EventKind::Access(_)) {
            return;
        }
        for path in e.paths {
            counter.project_event(&path);
            task_events.changed(&path);
            if path.ends_with("intent.json") || path.ends_with("state.pulse") {
                stop.notify_one();
            }
            if path.ends_with("health.pulse") {
                health.notify_one();
            }
            if path.ends_with(".hiai/traffic.pulse")
                || path.ends_with(".hiai/recovery.pulse")
                || path.ends_with(".hiai/team.pulse")
            {
                traffic.notify_one();
            }
            push.changed(&path);
        }
    })?;
    let mut monitor = Monitor {
        watcher,
        paths: HashSet::new(),
    };
    monitor.sync(&library, &dir)?;
    let watched = Arc::new(Mutex::new(monitor));
    let (watch, lib, state) = (Arc::downgrade(&watched), library.clone(), dir.clone());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        if !dir.wanted(generation)? {
            return Ok(());
        }
        tasks.start(library.clone());
        recovery.start_daemon(library, move || {
            if let Some(watch) = watch.upgrade()
                && let Ok(mut w) = watch.lock()
            {
                let _ = w.sync(&lib, &state);
            }
        });
        health::start_daemon(config, activity);
        meter.start();
        report.worker = Some(std::process::id());
        dir.publish(&report)?;
        let release_dir = dir.clone();
        tokio::task::spawn_blocking(move || {
            if release_dir.wanted(generation).unwrap_or(false)
                && super::release_notices::resume(&release_dir).is_err()
            {
                eprintln!("升级说明暂未完成，保留已记录的处理进度");
            }
        });
        while dir.wanted(generation)? {
            control.notified().await;
        }
        Ok::<_, anyhow::Error>(())
    });
    // Drop subscriptions, cancel parked async tasks and finish outstanding
    // blocking calls before the next owner can take the worker lock.
    drop(watched);
    drop(runtime);
    drop(active);
    dir.pulse();
    result
}
