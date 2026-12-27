//! Legacy Codex desktop registration. Only the desktop may write its live index.
//! Never call project/create, thread/start, or thread/metadata/update here.
use crate::{codex_sidebar, desktop, desktop_project, providers, store::Store};
use anyhow::{Context, Result, bail, ensure};
use notify::{EventKind, RecursiveMode, Watcher};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fmt::Write as _,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Entry = Option<(String, Option<String>)>;
const REPAIR: &str =
    "请保存工作并完全退出 Codex 桌面版，再用 hiai team sidebar <角色> --sync 核对修复";
const TIMEOUT: &str = "等待 Codex 桌面项目确认超时，状态未确认，未再次打开或另建项目";
const PENDING: &str =
    "上次打开请求尚未确认，不会重复发送。请在 Codex 桌面版手动打开原目录后再启动团队";

pub(crate) fn has_pending(db: &Store) -> Result<bool> {
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hiai_desktop_project_requests WHERE host='codex')",
        [],
        |r| r.get(0),
    )?)
}

/// This nonce identifies a local launch attempt, not the eventual Codex ID.
/// Only write to the HIAI project DB, never to a desktop-owned index.
struct Intent<'a> {
    db: &'a Connection,
    name: String,
    path: String,
    nonce: Option<String>,
}
impl<'a> Intent<'a> {
    fn load(db: &'a Connection, root: &Path) -> Result<Self> {
        let name = desktop_project::name(root)?;
        let path = desktop_project::display(root)?;
        let row:Option<(String,String,String)>=db.query_row(
            "SELECT proposed_id,name,root FROM hiai_desktop_project_requests WHERE host='codex'",
            [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let nonce = if let Some((token, label, dir)) = row {
            ensure!(
                name == label && path == dir,
                "Codex 未决请求的名称或目录已变化，未再次打开。{PENDING}"
            );
            ensure!(
                Uuid::parse_str(&token).is_ok_and(|id| !id.is_nil() && id.to_string() == token),
                "Codex 未决请求标识无效，未再次打开"
            );
            Some(token)
        } else {
            None
        };
        Ok(Self {
            db,
            name,
            path,
            nonce,
        })
    }
    fn reserve(&mut self) -> Result<()> {
        ensure!(self.nonce.is_none(), PENDING);
        ensure!(self.db.is_autocommit(), "打开前必须能独立持久化请求");
        let id = Uuid::new_v4().to_string();
        let inserted=self.db.execute(
            "INSERT OR IGNORE INTO hiai_desktop_project_requests(host,proposed_id,name,root) VALUES('codex',?1,?2,?3)",
            params![id,self.name,self.path])?;
        ensure!(inserted == 1, PENDING);
        self.nonce = Some(id);
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        if let Some(id) = &self.nonce {
            let n=self.db.execute(
                "DELETE FROM hiai_desktop_project_requests WHERE host='codex' AND proposed_id=?1 AND name=?2 AND root=?3",
                params![id,self.name,self.path])?;
            ensure!(n == 1, "Codex 请求已变化，未清除其他请求");
        }
        Ok(())
    }
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .context(TIMEOUT)
}

fn open_link(root: &Path) -> Result<String> {
    let path = desktop_project::display(root)?;
    let mut link = String::from("codex://new?path=");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            link.push(byte as char);
        } else {
            write!(link, "%{byte:02X}")?;
        }
    }
    Ok(link)
}

fn relevant(event: &notify::Event) -> bool {
    // Ignore reads, including those caused by inspecting our own snapshot.
    !matches!(event.kind, EventKind::Access(_))
        && event.paths.iter().any(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                let file = n.to_ascii_lowercase();
                file.starts_with(".codex-global-state.sqlite") || file.starts_with("state_5.sqlite")
            })
        })
}

pub(crate) struct Signals {
    _watch: notify::RecommendedWatcher,
    rx: Receiver<notify::Result<()>>,
}

impl Signals {
    pub(crate) fn subscribe(dir: &Path) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if matches!(&event,Ok(e) if !relevant(e)) {
                    return;
                }
                // One pending notification suffices. The next read checks all three fields.
                let _ = tx.try_send(event.map(|_| ()));
            })?;
        watcher.watch(dir, RecursiveMode::NonRecursive)?;
        Ok(Self {
            _watch: watcher,
            rx,
        })
    }
    fn first_event(&self, deadline: Instant) -> Result<()> {
        match self.rx.recv_timeout(remaining(deadline)?) {
            Ok(signal) => signal.context("Codex 侧栏通知失败，未再次打开"),
            Err(RecvTimeoutError::Timeout) => bail!(TIMEOUT),
            Err(RecvTimeoutError::Disconnected) => bail!("Codex 侧栏通知中断，未再次打开"),
        }
    }

    pub(crate) fn wait(&self, deadline: Instant) -> Result<()> {
        self.coalesce(deadline, Duration::from_millis(125))
    }

    /// Start a bounded coalescing window only *after* a relevant OS event.
    /// In particular an idle database never initiates another project/list.
    fn coalesce(&self, deadline: Instant, delay: Duration) -> Result<()> {
        self.first_event(deadline)?;
        let end = Instant::now() + delay.min(remaining(deadline)? / 2);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(signal) => signal.context("无法合并 Codex 项目事件")?,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => bail!("Codex 侧栏通知中断，未再次打开"),
            }
        }
        Ok(())
    }
}

trait Backend {
    fn project(&mut self, time: Duration) -> Result<Option<String>>;
    fn sidebar(&mut self) -> Result<Entry>;
    fn subscribe(&mut self) -> Result<()>;
    fn backup(&mut self) -> Result<()>;
    fn open(&mut self, uri: &str) -> Result<()>;
    fn wait(&mut self, deadline: Instant, delay: Duration) -> Result<()>;
}

struct Local<'a> {
    root: &'a Path,
    name: String,
    signals: Option<Signals>,
}
impl Backend for Local<'_> {
    fn project(&mut self, time: Duration) -> Result<Option<String>> {
        providers::find_codex_project(self.root, &self.name, time)
    }
    fn sidebar(&mut self) -> Result<Entry> {
        codex_sidebar::native_project(self.root)
    }
    fn subscribe(&mut self) -> Result<()> {
        self.signals = Some(Signals::subscribe(&codex_sidebar::watch_dir()?)?);
        Ok(())
    }
    fn backup(&mut self) -> Result<()> {
        codex_sidebar::backup_before_open(self.root)
    }
    fn open(&mut self, uri: &str) -> Result<()> {
        desktop::open_codex_uri(uri)
    }
    fn wait(&mut self, deadline: Instant, delay: Duration) -> Result<()> {
        self.signals
            .as_ref()
            .context("未订阅桌面事件")?
            .coalesce(deadline, delay)
    }
}

pub fn prepare(db: &Store, timeout: Duration) -> Result<String> {
    let root = &db.root;
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("Codex 项目等待时间无效")?;
    let mut local = Local {
        root,
        name: desktop_project::name(root)?,
        signals: None,
    };
    register(&mut local, &db.conn, root, deadline)
}

fn register(
    host: &mut impl Backend,
    conn: &Connection,
    root: &Path,
    deadline: Instant,
) -> Result<String> {
    remaining(deadline)?;
    let mut intent = Intent::load(conn, root)?;
    let outcome = prepare_once(host, root, deadline, &mut intent).and_then(|id| {
        remaining(deadline)?;
        intent.clear()?;
        Ok(id)
    });
    match outcome {
        Err(e) if intent.nonce.is_some() => bail!("{e}。{PENDING}"),
        other => other,
    }
}

fn prepare_once(
    host: &mut impl Backend,
    root: &Path,
    deadline: Instant,
    intent: &mut Intent<'_>,
) -> Result<String> {
    let mut expected = host.project(remaining(deadline)?)?;
    remaining(deadline)?;
    let initial = host.sidebar()?;
    remaining(deadline)?;
    match (&initial, expected.as_deref()) {
        (Some((_, Some(id))), Some(canonical)) => {
            ensure!(id == canonical, "Codex 项目与侧栏映射冲突，拒绝重建");
            return Ok(id.clone());
        }
        (None, _) if intent.nonce.is_some() => bail!("尚无对应的侧栏项目"),
        (None, Some(_)) => bail!("Codex 已有同名同目录项目，但侧栏缺失。{REPAIR}"),
        _ => {}
    }
    let mut observed = initial;
    host.subscribe()?;
    remaining(deadline)?;
    // Close the read/subscribe race. An incomplete existing entry can only
    // advance through the desktop's own events, never through another open.
    if observed.is_none() {
        observed = host.sidebar()?;
        remaining(deadline)?;
    }
    if observed.is_none() {
        host.backup()?;
        // The backup and first lookup are not atomic with external desktop
        // registration. Check both sides again, then open at most once.
        expected = host.project(remaining(deadline)?)?;
        remaining(deadline)?;
        observed = host.sidebar()?;
        remaining(deadline)?;
        if observed.is_none() {
            ensure!(expected.is_none(), "Codex 已有项目但侧栏缺失。{REPAIR}");
            let uri = open_link(root)?;
            remaining(deadline)?;
            intent.reserve()?;
            remaining(deadline)?;
            host.open(&uri).context("Codex 打开请求未确认，未重试")?;
        }
    }
    let mut legacy = if let Some((id, mapped)) = observed {
        ensure!(
            mapped.is_none() || expected.is_none() || expected == mapped,
            "Codex 项目映射发生冲突"
        );
        expected = expected.or(mapped);
        Some(id)
    } else {
        None
    };

    // SQLite may generate several WAL/SHM changes for one update. Don't let
    // app-server startup side effects create a fast self-triggering loop.
    let mut unconfirmed = 0u32;
    loop {
        remaining(deadline)?;
        let entry = host.sidebar()?;
        remaining(deadline)?;
        match entry {
            Some((id, mapping)) => {
                ensure!(
                    legacy.as_ref().is_none_or(|old| old == &id),
                    "Codex 项目侧栏 ID 已改变，拒绝继续"
                );
                if let Some(mapped) = mapping {
                    ensure!(
                        expected.as_ref().is_none_or(|old| old == &mapped),
                        "Codex 项目归属发生变化"
                    );
                    if let Some(canonical) = host.project(remaining(deadline)?)? {
                        ensure!(canonical == mapped, "Codex 项目与侧栏映射不一致，拒绝继续");
                        remaining(deadline)?;
                        ensure!(
                            host.sidebar()? == Some((id, Some(mapped))),
                            "核验期间 Codex 侧栏归属发生变化"
                        );
                        remaining(deadline)?;
                        return Ok(canonical);
                    }
                    expected = Some(mapped);
                }
                legacy = Some(id)
            }
            None => ensure!(legacy.is_none(), "Codex 侧栏项目已移除，拒绝再次打开"),
        }
        host.wait(
            deadline,
            Duration::from_millis(125u64 << unconfirmed.min(5)),
        )?;
        unconfirmed = unconfirmed.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const ROOT: &str = r"\\?\E:\Work\中 &#+%";
    #[derive(Default)]
    struct Mock {
        canonical: Option<String>,
        entry: Entry,
        steps: VecDeque<Entry>,
        actions: Vec<&'static str>,
        fail_backup: bool,
        race: bool,
        late: bool,
        launch_err: bool,
        delays: Vec<Duration>,
    }
    fn ready() -> Entry {
        Some(("legacy".into(), Some("p".into())))
    }
    impl Backend for Mock {
        fn project(&mut self, time: Duration) -> Result<Option<String>> {
            assert!(!time.is_zero() && time <= Duration::from_secs(2));
            self.actions.push("project");
            Ok(self.canonical.clone())
        }
        fn sidebar(&mut self) -> Result<Entry> {
            Ok(self.entry.clone())
        }
        fn subscribe(&mut self) -> Result<()> {
            self.actions.push("subscribe");
            Ok(())
        }
        fn backup(&mut self) -> Result<()> {
            self.actions.push("backup");
            if self.race {
                self.canonical = Some("raced".into())
            }
            ensure!(!self.fail_backup, "backup failed");
            Ok(())
        }
        fn open(&mut self, uri: &str) -> Result<()> {
            self.actions.push("open");
            assert_eq!(
                uri,
                "codex://new?path=E%3A%5CWork%5C%E4%B8%AD%20%26%23%2B%25"
            );
            ensure!(!self.launch_err, "simulated launch uncertainty");
            if !self.late {
                self.canonical = Some("p".into());
            }
            Ok(())
        }
        fn wait(&mut self, _: Instant, delay: Duration) -> Result<()> {
            self.actions.push("event");
            self.delays.push(delay);
            self.entry = self.steps.pop_front().context(TIMEOUT)?;
            if self.late && self.steps.is_empty() {
                self.canonical = Some("p".into());
            }
            Ok(())
        }
    }
    fn mailbox() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("team.sql")).unwrap();
        c
    }
    fn check(mock: &mut Mock) -> Result<String> {
        register(
            mock,
            &mailbox(),
            Path::new(ROOT),
            Instant::now() + Duration::from_secs(2),
        )
    }

    #[test]
    fn existing_project_needs_exact_both_sides_without_opening() {
        let mut m = Mock {
            canonical: Some("p".into()),
            entry: ready(),
            ..Mock::default()
        };
        assert_eq!(check(&mut m).unwrap(), "p");
        m.canonical = Some("other".into());
        assert!(check(&mut m).is_err());
        m.entry = None;
        assert!(
            check(&mut m)
                .unwrap_err()
                .to_string()
                .contains("hiai team sidebar")
        );
        assert_eq!(m.actions, ["project"; 3]);
    }
    #[test]
    fn opens_once_after_subscribing_and_backup_then_validates_complete_mapping() {
        let mut m = Mock {
            steps: VecDeque::from([None, Some(("legacy".into(), None)), ready()]),
            ..Mock::default()
        };
        assert_eq!(check(&mut m).unwrap(), "p");
        assert_eq!(
            m.actions,
            [
                "project",
                "subscribe",
                "backup",
                "project",
                "open",
                "event",
                "event",
                "event",
                "project"
            ]
        );
    }
    #[test]
    fn incomplete_mapping_waits_without_open_and_rejects_id_changes() {
        let mut m = Mock {
            entry: Some(("legacy".into(), None)),
            canonical: Some("p".into()),
            steps: VecDeque::from([ready()]),
            ..Mock::default()
        };
        assert_eq!(check(&mut m).unwrap(), "p");
        m.entry = Some(("other-legacy".into(), None));
        m.steps.push_back(ready());
        assert!(check(&mut m).is_err());
        assert!(!m.actions.contains(&"open") && !m.actions.contains(&"backup"));
    }
    #[test]
    fn expired_or_conflicting_state_does_not_launch_or_retry() {
        let mut m = Mock::default();
        assert!(register(&mut m, &mailbox(), Path::new(ROOT), Instant::now()).is_err());
        assert!(m.actions.is_empty());
        m.fail_backup = true;
        assert!(check(&mut m).is_err());
        m.fail_backup = false;
        m.race = true;
        assert!(check(&mut m).is_err());
        assert!(!m.actions.contains(&"open"));
        let mut pending = Mock::default();
        assert!(check(&mut pending).is_err());
        assert_eq!(pending.actions.iter().filter(|s| **s == "open").count(), 1);
        let mut changed = Mock {
            steps: VecDeque::from([Some(("legacy".into(), Some("conflict".into())))]),
            ..Mock::default()
        };
        assert!(check(&mut changed).is_err());
        assert_eq!(changed.actions.iter().filter(|s| **s == "open").count(), 1);
    }
    #[test]
    fn notifications_only_consider_sidebar_files() {
        use notify::{Event, event::AccessKind};
        let event = |name: &str| Event::new(EventKind::Any).add_path(name.into());
        assert!(relevant(&event(".codex-global-state.sqlite")));
        assert!(relevant(&event(".codex-global-state.sqlite-wal")));
        assert!(relevant(&event("state_5.sqlite")));
        assert!(relevant(&event("state_5.sqlite-wal")));
        assert!(!relevant(&event("state_6.sqlite-wal")));
        assert!(!relevant(&event("other.sqlite")));
        assert!(!relevant(
            &Event::new(EventKind::Access(AccessKind::Read))
                .add_path(".codex-global-state.sqlite".into())
        ));
    }
    #[test]
    fn isolated_wal_write_wakes_a_real_subscription() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let signals = Signals::subscribe(tmp.path())?;
        std::fs::write(
            tmp.path().join(".codex-global-state.sqlite-wal"),
            b"fixture",
        )?;
        signals.wait(Instant::now() + Duration::from_secs(3))?;
        Ok(())
    }

    #[test]
    fn launch_intent_survives_timeout_and_reopening_the_mailbox() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("test.sqlite");
        let db = Connection::open(&path)?;
        db.execute_batch(include_str!("team.sql"))?;
        let root = Path::new(ROOT);
        let deadline = || Instant::now() + Duration::from_secs(2);
        let mut m = Mock::default();
        let err = register(&mut m, &db, root, deadline()).unwrap_err();
        assert!(err.to_string().contains(PENDING));
        let nonce = Intent::load(&db, root)?.nonce.unwrap();
        drop(db);
        let db = Connection::open(&path)?;
        m.canonical = None;
        let err = register(&mut m, &db, root, deadline()).unwrap_err();
        assert!(err.to_string().contains(PENDING));
        assert_eq!(Intent::load(&db, root)?.nonce.as_ref(), Some(&nonce));
        m.entry = ready();
        m.canonical = Some("other".into());
        assert!(register(&mut m, &db, root, deadline()).is_err());
        assert_eq!(Intent::load(&db, root)?.nonce.as_ref(), Some(&nonce));
        m.canonical = Some("p".into());
        assert_eq!(register(&mut m, &db, root, deadline())?, "p");
        assert!(Intent::load(&db, root)?.nonce.is_none());
        assert_eq!(m.actions.iter().filter(|s| **s == "open").count(), 1);
        Ok(())
    }

    #[test]
    fn intent_is_exclusive_exact_and_never_clears_another_request() -> Result<()> {
        let db = mailbox();
        let root = Path::new(ROOT);
        db.execute(
            "INSERT INTO hiai_desktop_project_requests VALUES('agy','keep','x','x')",
            [],
        )?;
        let mut first = Intent::load(&db, root)?;
        let mut second = Intent::load(&db, root)?;
        first.reserve()?;
        assert!(second.reserve().is_err());
        assert!(Intent::load(&db, Path::new("E:/different")).is_err());
        db.execute(
            "UPDATE hiai_desktop_project_requests SET proposed_id=? WHERE host='codex'",
            [Uuid::new_v4().to_string()],
        )?;
        assert!(first.clear().is_err());
        let current = Intent::load(&db, root)?;
        db.execute(
            "UPDATE hiai_desktop_project_requests SET name='different' WHERE host='codex'",
            [],
        )?;
        assert!(current.clear().is_err());
        assert!(Intent::load(&db, root).is_err());
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM hiai_desktop_project_requests",
                [],
                |r| r.get::<_, i32>(0)
            )?,
            2
        );
        Ok(())
    }

    #[test]
    fn uncertain_shell_launch_never_replayed_and_failed_backup_never_reserves() -> Result<()> {
        let db = mailbox();
        let root = Path::new(ROOT);
        let mut m = Mock {
            fail_backup: true,
            ..Mock::default()
        };
        let run = |m: &mut Mock| register(m, &db, root, Instant::now() + Duration::from_secs(2));
        assert!(run(&mut m).is_err());
        assert!(Intent::load(&db, root)?.nonce.is_none());
        m.fail_backup = false;
        m.launch_err = true;
        assert!(run(&mut m).is_err());
        assert!(Intent::load(&db, root)?.nonce.is_some());
        assert!(run(&mut m).is_err());
        assert_eq!(m.actions.iter().filter(|s| **s == "open").count(), 1);
        Ok(())
    }

    #[test]
    fn mapping_arrives_before_canonical_and_only_rechecks_on_events() -> Result<()> {
        let mut m = Mock {
            late: true,
            steps: VecDeque::from([ready(), ready(), ready()]),
            ..Mock::default()
        };
        assert_eq!(check(&mut m)?, "p");
        assert_eq!(m.actions.iter().filter(|s| **s == "open").count(), 1);
        assert_eq!(m.actions.iter().filter(|s| **s == "event").count(), 3);
        assert_eq!(
            m.delays,
            [
                Duration::from_millis(125),
                Duration::from_millis(250),
                Duration::from_millis(500)
            ]
        );
        Ok(())
    }
}
