//! The controller serializes commands. The supervisor waits on its own
//! child, never on a PID from disk. Stop requests are generation-specific.
use super::{
    Operation, process,
    state::{Dir, Report},
};
use anyhow::{Context, Result, bail, ensure};
use notify::{RecursiveMode, Watcher};
use std::{
    fs::{File, TryLockError},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};
use uuid::Uuid;

const START_WAIT: Duration = Duration::from_secs(20);
const STOP_WAIT: Duration = Duration::from_secs(75);
const RETRIES: [u64; 5] = [300, 900, 2_000, 4_000, 8_000];

struct Events {
    _watch: notify::RecommendedWatcher,
    changed: Receiver<()>,
}
impl Events {
    fn new(dir: &Dir) -> Result<Self> {
        let (tx, changed) = mpsc::sync_channel(1);
        let mut watch = notify::recommended_watcher(move |r: notify::Result<notify::Event>| {
            if r.is_ok_and(|e| {
                !matches!(e.kind, notify::EventKind::Access(_))
                    && e.paths.iter().any(|p| {
                        p.ends_with("state.pulse")
                            || p.ends_with("intent.json")
                            || p.ends_with("report.json")
                    })
            }) {
                let _ = tx.try_send(());
            }
        })?;
        watch.watch(&dir.0, RecursiveMode::NonRecursive)?;
        Ok(Self {
            _watch: watch,
            changed,
        })
    }
    fn wait(&self, until: Instant) -> Result<bool> {
        let remain = until.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            return Ok(false);
        }
        match self.changed.recv_timeout(remain) {
            Ok(()) => Ok(true),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => bail!("后台状态监听已关闭"),
        }
    }
    fn acquire(&self, dir: &Dir) -> Result<File> {
        let until = Instant::now() + STOP_WAIT + START_WAIT;
        loop {
            match dir.lock("control.lock") {
                Ok(f) => return Ok(f),
                Err(e)
                    if matches!(
                        e.downcast_ref::<TryLockError>(),
                        Some(TryLockError::WouldBlock)
                    ) =>
                {
                    ensure!(self.wait(until)?, "另一项后台操作尚未完成")
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub(super) fn operate(op: Operation) -> Result<()> {
    let Some(dir) = Dir::open(!matches!(op, Operation::Stop))? else {
        return Ok(());
    };
    let events = Events::new(&dir)?;
    let lock = events.acquire(&dir)?;
    let result = (|| {
        if matches!(op, Operation::Stop | Operation::Restart) {
            stop(&dir, &events)?;
        }
        if !matches!(op, Operation::Stop) {
            start(&dir, &events)?;
        }
        Ok(())
    })();
    drop(lock);
    dir.pulse();
    result
}

fn stop(dir: &Dir, events: &Events) -> Result<()> {
    let current = dir.report()?;
    if !dir.occupied()? {
        if let Some(mut r) = current
            && r.failed
        {
            r.failed = false;
            dir.request(r.generation, false)?;
            dir.publish(&r)?;
        }
        return Ok(());
    }
    let gen_id = current.context("后台尚未完成初始化")?.generation;
    dir.request(gen_id, false)?;
    let until = Instant::now() + STOP_WAIT;
    while dir.occupied()? {
        if !events.wait(until)? && dir.occupied()? {
            bail!("后台正在完成已认领的投递，尚未退出。未强制终止或启动第二个实例")
        }
    }
    Ok(())
}

fn start(dir: &Dir, events: &Events) -> Result<()> {
    let mut launched = None;
    let generation = if dir.occupied()? {
        let id = dir.report()?.context("后台尚未完成启动")?.generation;
        ensure!(dir.wanted(id)?, "旧实例正在退出，请稍后启动");
        id
    } else {
        let id = Uuid::new_v4();
        dir.request(id, true)?;
        match process::spawn(&["daemon", "supervise", &id.to_string()], true) {
            Ok(child) => launched = Some(child),
            Err(e) => {
                dir.request(id, false)?;
                return Err(e).context("启动后台监督进程失败");
            }
        }
        id
    };
    let until = Instant::now() + START_WAIT;
    let result = (|| {
        loop {
            if let Some(r) = dir.report()?
                && r.generation == generation
            {
                ensure!(!r.failed, "后台反复异常退出，已暂停重启");
                if r.worker.is_some() && dir.held("worker.lock")? && dir.wanted(generation)? {
                    return Ok(());
                }
            }
            if let Some(child) = launched.as_mut()
                && child.try_wait()?.is_some()
            {
                bail!("后台退出，未完成就绪确认");
            }
            if !events.wait(until)? {
                bail!("后台未在时限内就绪");
            }
        }
    })();
    if result.is_err() && launched.is_some() && dir.wanted(generation)? {
        dir.request(generation, false)?;
    }
    // A short-lived CLI exits immediately. In a long-lived workbench reap
    // our child without blocking UI shutdown, including on Unix.
    if let Some(mut child) = launched {
        let _ = std::thread::Builder::new()
            .name("hiai-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
    result
}

pub(super) fn supervise(generation: Uuid) -> Result<()> {
    let dir = Dir::existing()?;
    let owner = dir.lock("supervisor.lock")?;
    ensure!(
        dir.wanted(generation)? && !dir.held("worker.lock")?,
        "失效的启动请求"
    );
    let events = Events::new(&dir)?;
    // Observe the previous version before publishing the new supervisor.
    // Notification failures must never prevent the user's daemon from starting.
    if super::release_notices::observe(&dir).is_err() {
        eprintln!("无法确认升级说明状态，未签发新的通知");
    }
    let mut report = Report {
        generation,
        supervisor: std::process::id(),
        worker: None,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        since_ms: crate::store::now(),
        restarts: 0,
        failed: false,
    };
    let mut consecutive = 0usize;
    let result = (|| -> Result<()> {
        while dir.wanted(generation)? {
            dir.publish(&report)?;
            let started = Instant::now();
            // Only this child executes the actual monitor. A rejected launch
            // or a premature exit cannot start a second owner concurrently.
            if let Ok(mut worker) =
                process::spawn(&["daemon", "worker", &generation.to_string()], false)
            {
                worker.wait().context("无法确认后台进程退出")?;
            }
            if !dir.wanted(generation)? {
                break;
            }
            if started.elapsed() >= Duration::from_secs(60) {
                consecutive = 0;
            }
            let Some(ms) = RETRIES.get(consecutive) else {
                bail!("后台连续异常，已停止自动重启")
            };
            report.restarts = report.restarts.saturating_add(1);
            report.since_ms = crate::store::now();
            dir.publish(&report)?;
            let until = Instant::now() + Duration::from_millis(*ms);
            while dir.wanted(generation)? && events.wait(until)? {}
            consecutive += 1;
        }
        Ok(())
    })();
    report.failed = result.is_err();
    let _ = dir.publish(&report);
    drop(owner);
    dir.pulse();
    result
}
