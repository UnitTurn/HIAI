//! Persistence evidence for an exact, already authorized native Codex peer.
//! The caller owns HIAI grant, registration and managed-session checks. Nothing
//! here contacts an app server, loads a turn, or reads a transcript.
use crate::{
    codex_sidebar::plain,
    desktop_project::{display, matches_root},
    identity::{Host, Peer},
    routing::local_root,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Statement};
use std::{
    env, fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Presence {
    /// Recoverable storage is present. This says nothing about current residency.
    Eligible,
    Invalid,
    Unknown,
}

fn home() -> Option<PathBuf> {
    let path = env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            env::var_os(key).map(|v| PathBuf::from(v).join(".codex"))
        })?;
    local_root(&path)
}

pub(crate) fn inspect(root: &Path, peer: Peer) -> Presence {
    inspect_many(root, &[peer])[0]
}

pub(crate) fn inspect_many(root: &Path, peers: &[Peer]) -> Vec<Presence> {
    if !peers.iter().any(|p| p.host == Host::Codex) {
        return vec![Presence::Unknown; peers.len()];
    }
    home()
        .and_then(|base| inspect_at(&base, root, peers).ok())
        .unwrap_or_else(|| vec![Presence::Unknown; peers.len()])
}

const STATE: &str = "state_5.sqlite";
const DESKTOP: &str = ".codex-global-state.sqlite";
const QUEUE: &str = "queue_1.sqlite";

fn sidecar(base: &Path, name: &str, suffix: &str) -> Result<bool> {
    let file = base.join(format!("{name}{suffix}"));
    match file.symlink_metadata() {
        Ok(_) => {
            plain(&file, false)?;
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn stamp(path: &Path) -> Result<(u64, SystemTime)> {
    plain(path, false)?;
    let meta = path.symlink_metadata()?;
    Ok((meta.len(), meta.modified()?))
}

fn read_index<T>(
    base: &Path,
    name: &str,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let path = base.join(name);
    let before = stamp(&path)?;
    let wal = sidecar(base, name, "-wal")?;
    ensure!(
        wal == sidecar(base, name, "-shm")? && !sidecar(base, name, "-journal")?,
        "unstable index"
    );
    // SQLite can create -shm and -wal even on a READ_ONLY open of a closed
    // WAL database. Use immutable only for a quiescent WAL file, never when
    // an uncheckpointed WAL exists. Reject the snapshot if a writer returns.
    let mut header = [0u8; 20];
    fs::File::open(&path)?.read_exact(&mut header)?;
    let quiescent = !wal && header[18..] == [2, 2];
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = if quiescent {
        let mut uri = display(&path)?
            .replace('\\', "/")
            .replace('%', "%25")
            .replace('?', "%3F")
            .replace('#', "%23");
        if !uri.starts_with('/') {
            uri.insert(0, '/');
        }
        Connection::open_with_flags(
            format!("file:{uri}?immutable=1"),
            flags | OpenFlags::SQLITE_OPEN_URI,
        )?
    } else {
        Connection::open_with_flags(&path, flags)?
    };
    conn.busy_timeout(Duration::ZERO)?;
    conn.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let result = read(&conn)?;
    if quiescent {
        ensure!(
            before == stamp(&path)?
                && !sidecar(base, name, "-wal")?
                && !sidecar(base, name, "-shm")?
                && !sidecar(base, name, "-journal")?,
            "index changed"
        );
    }
    Ok(result)
}

/// A positive result vetoes adding a wake-up to an existing queue. Unknown
/// is distinct from a known empty queue. Never load the queued items.
pub(crate) fn queue_occupied(peer: Peer) -> Option<bool> {
    if peer.host != Host::Codex || peer.id.is_nil() {
        return None;
    }
    queue_at(&home()?, peer).ok()
}

fn queue_at(base: &Path, peer: Peer) -> Result<bool> {
    read_index(base, QUEUE, |conn| {
        let recognized: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='queued_items')
             AND EXISTS(SELECT 1 FROM pragma_table_info('queued_items')
                        WHERE name='thread_id' AND upper(type)='TEXT')",
            [],
            |r| r.get(0),
        )?;
        ensure!(recognized, "unsupported Codex queue");
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM queued_items WHERE thread_id=? COLLATE BINARY)",
            [peer.id.to_string()],
            |r| r.get(0),
        )?)
    })
}

fn inspect_at(base: &Path, root: &Path, peers: &[Peer]) -> Result<Vec<Presence>> {
    let root = local_root(root).context("invalid local project")?;
    read_index(base, STATE, |conn| read_threads(conn, base, &root, peers))
}

/// Index evidence only. An ancestor is NEVER a grant. The meter must still
/// verify the user's exact assignment and file before opening a data stream.
/// Transport, wake and routing continue to use check() with exact cwd.
pub(crate) struct MeterSource {
    pub file: PathBuf,
    pub ancestor: Option<PathBuf>,
    pub origin: String,
    pub base: PathBuf,
}

/// Use the same read-only WAL/immutable handling as the thread index. Do
/// not call the sidebar migration adapter, which may initialize sidecars.
pub(crate) fn meter_settings<T>(
    base: &Path,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    ensure!(home().as_deref() == Some(base), "Codex home changed");
    meter_read(base, DESKTOP, read)
}

fn meter_read<T>(
    base: &Path,
    name: &str,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    unique_file(&base.join(name))?;
    for suffix in ["-wal", "-shm"] {
        if sidecar(base, name, suffix)? {
            unique_file(&base.join(format!("{name}{suffix}")))?;
        }
    }
    read_index(base, name, read)
}

/// Check link count on an attributes-only handle. No data access requested.
pub(crate) fn unique_file(path: &Path) -> Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        };
        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the borrowed metadata handle and output live through the call.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        ensure!(
            ok != 0
                && info.nNumberOfLinks == 1
                && info.dwFileAttributes
                    & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == 0,
            "unsupported Codex file"
        );
        Ok(format!(
            "{}-{}-{}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file() && metadata.nlink() == 1,
            "unsupported Codex file"
        );
        Ok(format!("{}-{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(any(windows, unix)))]
    anyhow::bail!("unsupported file identity")
}

pub(crate) fn meter_watch_dir() -> Option<PathBuf> {
    home()
}

pub(crate) fn meter_index_event(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        [STATE, DESKTOP].iter().any(|key| {
            n.strip_prefix(key)
                .is_some_and(|s| matches!(s, "" | "-wal" | "-journal"))
        })
    })
}

pub(crate) fn meter_source(root: &Path, peer: Peer) -> Result<MeterSource> {
    meter_source_at(&home().context("missing local Codex home")?, root, peer)
}

#[cfg(test)]
fn meter_at(base: &Path, root: &Path, peer: Peer) -> Result<PathBuf> {
    let indexed = meter_source_at(base, root, peer)?;
    ensure!(indexed.ancestor.is_none(), "no exact project");
    Ok(indexed.file)
}

fn meter_source_at(base: &Path, root: &Path, peer: Peer) -> Result<MeterSource> {
    ensure!(
        peer.host == Host::Codex && !peer.id.is_nil(),
        "invalid Codex peer"
    );
    let root = local_root(root).context("invalid local project")?;
    meter_read(base, STATE, |conn| {
        let mut stmt = thread_statement(conn)?;
        let id = peer.id.to_string();
        let (cwd, file, origin) = stmt.query_row(rusqlite::params![id, true], |row| {
            if row.get::<_, bool>(1)? || row.get::<_, bool>(2)? || !row.get::<_, bool>(3)? {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        // Compare only against the already validated project and its real
        // directory components. Never traverse a path supplied by the index.
        let matched = root
            .ancestors()
            .find(|dir| matches_root(dir, Path::new(&cwd)))
            .context("unrelated desktop project")?;
        let ancestor = if matched == root {
            None
        } else {
            ensure!(
                matched.parent().is_some()
                    && matches!(origin.as_str(), "user" | "agent_created_thread"),
                "not an existing desktop thread"
            );
            Some(matched.to_owned())
        };
        let file =
            rollout_path(base, &id, Path::new(&file))?.context("no verified desktop rollout")?;
        Ok(MeterSource {
            file,
            ancestor,
            origin,
            base: base.to_owned(),
        })
    })
}

fn read_threads(
    conn: &Connection,
    base: &Path,
    root: &Path,
    peers: &[Peer],
) -> Result<Vec<Presence>> {
    let mut stmt = thread_statement(conn)?;
    Ok(peers
        .iter()
        .map(|peer| {
            if peer.host != Host::Codex {
                return Presence::Unknown;
            }
            if peer.id.is_nil() {
                return Presence::Invalid;
            }
            match check(&mut stmt, base, root, *peer, false) {
                Ok(Some(_)) => Presence::Eligible,
                Ok(None) => Presence::Invalid,
                Err(_) => Presence::Unknown,
            }
        })
        .collect())
}

fn thread_statement(conn: &Connection) -> Result<Statement<'_>> {
    let recognized: bool = conn.query_row(
        "SELECT count(*)=2
           AND (SELECT group_concat(name) FROM pragma_table_info('threads') WHERE pk>0)='id'
           AND (SELECT group_concat(name) FROM pragma_table_info('thread_spawn_edges') WHERE pk>0)='child_thread_id'
         FROM sqlite_schema WHERE type='table' AND name IN ('threads','thread_spawn_edges')",
        [],
        |r| r.get(0),
    )?;
    ensure!(recognized, "unsupported Codex index");
    // Both lookups use the primary key. Query only eligibility predicates and
    // the two paths. No title, preview, turns, timestamps or unrelated IDs.
    Ok(conn.prepare(
        "SELECT cwd, coalesce(archived,1)<>0 OR archived_at IS NOT NULL,
          attached_thread_parent_id IS NOT NULL OR agent_path IS NOT NULL OR
          coalesce(thread_source,'') IN ('hiai.team','hiai') OR
          EXISTS(SELECT 1 FROM thread_spawn_edges WHERE child_thread_id=?1),
          source IN ('vscode','cli') AND (NOT ?2 OR source COLLATE BINARY='vscode')
          AND history_mode='paginated' AND
          coalesce(thread_source,'') IN ('user','agent_created_thread','hiai.desktop'),
          coalesce(rollout_path,''), thread_source
         FROM threads WHERE id=?1 COLLATE BINARY",
    )?)
}

fn check(
    stmt: &mut Statement<'_>,
    base: &Path,
    root: &Path,
    peer: Peer,
    desktop_only: bool,
) -> Result<Option<PathBuf>> {
    let id = peer.id.to_string();
    let entry = stmt
        .query_row(rusqlite::params![id, desktop_only], |r| {
            let cwd: String = r.get(0)?;
            if !matches_root(root, Path::new(&cwd))
                || r.get::<_, bool>(1)?
                || r.get::<_, bool>(2)?
            {
                return Ok(None);
            }
            Ok(Some((r.get::<_, bool>(3)?, r.get::<_, String>(4)?)))
        })
        .optional()?;
    let Some(Some((supported, rollout))) = entry else {
        return Ok(None);
    };
    ensure!(supported, "unsupported Codex thread");
    // query_row released its read transaction before any filesystem checks.
    rollout_path(base, &id, Path::new(&rollout))
}

fn named_for(file: &str, id: &str) -> bool {
    let Some(stem) = file
        .strip_prefix("rollout-")
        .and_then(|v| v.strip_suffix(".jsonl"))
    else {
        return false;
    };
    // thread/revert may append a separate rollout UUID to the original thread ID.
    let original = match stem.split_once('_') {
        Some((name, suffix)) if uuid::Uuid::parse_str(suffix).is_ok() => name,
        Some(_) => return false,
        None => stem,
    };
    if original == id {
        return true;
    }
    let Some(stamp) = original.strip_suffix(id) else {
        return false;
    };
    const FORMAT: &[u8] = b"0000-00-00T00-00-00-";
    stamp.len() == FORMAT.len()
        && stamp.bytes().zip(FORMAT).all(|(c, &f)| {
            if f == b'0' {
                c.is_ascii_digit()
            } else {
                c == f
            }
        })
}

fn rollout_path(base: &Path, id: &str, raw: &Path) -> Result<Option<PathBuf>> {
    // Reject remote, relative, traversal and out-of-home paths lexically,
    // before touching any path supplied by the index.
    let Ok(text) = display(raw) else {
        return Ok(None);
    };
    let path = Path::new(&text);
    let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
        return Ok(None);
    };
    if !named_for(name, id) {
        return Ok(None);
    }
    let sessions = base.join("sessions");
    // A rollout is directly in sessions/ or at most YYYY/MM/DD below it.
    let Some(prefix) = path
        .ancestors()
        .take(5)
        .find(|p| matches_root(&sessions, p))
    else {
        return Ok(None);
    };
    let relative = path.strip_prefix(prefix)?;
    let directory = sessions.join(relative.parent().context("missing parent")?);
    let Some(directory) = local_root(&directory) else {
        return Ok(None);
    };
    let file = directory.join(name);
    match file.symlink_metadata() {
        Ok(meta) if meta.len() > 0 && plain(&file, false).is_ok() => Ok(Some(file)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Existing, validated directory only. Watching it must never create a lock.
pub(crate) fn writer_directory() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    local_root(&home()?.join("thread-writer-locks"))
}

/// An advisory writer conflict only. The caller must first require Eligible.
/// A different process can hold a writer and absence does not prove sleep.
pub(crate) fn resident(peer: Peer) -> Option<bool> {
    if peer.host != Host::Codex || peer.id.is_nil() {
        return None;
    }
    #[cfg(windows)]
    {
        writer_hint(&writer_directory()?, peer)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn writer_hint(dir: &Path, peer: Peer) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = dir.join(format!("{}.lock", peer.id));
    match file.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
        Ok(_) => plain(&file, false).ok()?,
    }
    let attempt = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&file)
        .and_then(|mut f| f.read(&mut [0u8; 1]));
    match attempt {
        Ok(_) => Some(false),
        Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => Some(true),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use uuid::Uuid;

    // Inject both roots directly. Never mutate process-wide environment
    // variables in a parallel test runner or consult a real user's index.
    struct Lab {
        db: Connection,
        home: PathBuf,
        root: PathBuf,
        _tmp: tempfile::TempDir,
    }

    fn peer() -> Peer {
        Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        }
    }

    impl Lab {
        fn new() -> Result<Self> {
            let tmp = tempfile::tempdir()?;
            let home = tmp.path().join("test home %23 #1/.codex");
            let root = tmp.path().join("临时 项目");
            fs::create_dir_all(home.join("sessions/2026/12/28"))?;
            fs::create_dir(&root)?;
            let db = Connection::open(home.join(STATE))?;
            db.execute_batch("CREATE TABLE threads(
                id TEXT PRIMARY KEY, cwd TEXT NOT NULL, rollout_path TEXT NOT NULL,
                source TEXT DEFAULT 'vscode', thread_source TEXT DEFAULT 'user',
                history_mode TEXT DEFAULT 'paginated', agent_path TEXT, attached_thread_parent_id TEXT,
                archived INTEGER DEFAULT 0, archived_at INTEGER);
                CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);")?;
            Ok(Self {
                db,
                home,
                root,
                _tmp: tmp,
            })
        }
        fn add(&self, p: Peer) -> Result<PathBuf> {
            let file = self.home.join(format!(
                "sessions/2026/12/28/rollout-2026-12-28T01-02-03-{}.jsonl",
                p.id
            ));
            fs::write(&file, b"opaque fixture")?;
            self.db.execute(
                "INSERT INTO threads(id,cwd,rollout_path) VALUES(?,?,?)",
                params![p.id.to_string(), self.root.to_str(), file.to_str()],
            )?;
            Ok(file)
        }
        fn check(&self, p: Peer) -> Presence {
            inspect_at(&self.home, &self.root, &[p])
                .map(|v| v[0])
                .unwrap_or(Presence::Unknown)
        }
    }

    #[test]
    fn meter_follows_only_the_indexed_desktop_rollout_for_this_project() -> Result<()> {
        let lab = Lab::new()?;
        let p = peer();
        let original = lab.add(p)?;
        let locate = || meter_at(&lab.home, &lab.root, p);
        assert_eq!(locate()?, original.canonicalize()?);
        assert!(meter_at(&lab.home, &lab.home, p).is_err());
        assert!(
            meter_at(
                &lab.home,
                &lab.root,
                Peer {
                    host: Host::Agy,
                    ..p
                }
            )
            .is_err()
        );
        lab.db.execute("UPDATE threads SET source='cli'", [])?;
        assert!(locate().is_err());
        assert_eq!(lab.check(p), Presence::Eligible);
        // A second valid-looking file does not select itself. Only the
        // matching index row can redirect the reader after a thread revert.
        let reverted =
            original.with_file_name(format!("rollout-{}_{}.jsonl", p.id, Uuid::new_v4()));
        fs::write(&reverted, b"fixture")?;
        lab.db.execute(
            "UPDATE threads SET source='vscode',rollout_path=?",
            [reverted.to_str()],
        )?;
        assert_eq!(locate()?, reverted.canonicalize()?);
        lab.db.execute("UPDATE threads SET archived=1", [])?;
        assert!(locate().is_err());
        lab.db.execute(
            "UPDATE threads SET archived=0,thread_source='hiai.team'",
            [],
        )?;
        assert!(locate().is_err());
        lab.db
            .execute("UPDATE threads SET thread_source='user'", [])?;
        lab.db.execute(
            "INSERT INTO thread_spawn_edges VALUES(?)",
            [p.id.to_string()],
        )?;
        assert!(locate().is_err());
        Ok(())
    }

    #[test]
    fn meter_candidate_needs_a_real_ancestor_and_cannot_authorize_a_wake() -> Result<()> {
        let lab = Lab::new()?;
        let p = peer();
        lab.add(p)?;
        let project = lab.root.join("subject");
        fs::create_dir(&project)?;
        let candidate = || meter_source_at(&lab.home, &project, p);
        assert_eq!(candidate()?.ancestor, Some(lab.root.canonicalize()?));
        assert_eq!(inspect_at(&lab.home, &project, &[p])?, [Presence::Invalid]);
        let sibling = lab.root.join("sub");
        fs::create_dir(&sibling)?;
        for wrong in [
            sibling,
            project.join("nested"),
            PathBuf::from(format!("{}/subject/..", display(&lab.root)?)),
            PathBuf::from("//invalid/share"),
        ] {
            lab.db
                .execute("UPDATE threads SET cwd=?", [wrong.to_str()])?;
            assert!(candidate().is_err());
        }
        lab.db.execute(
            "UPDATE threads SET cwd=?, attached_thread_parent_id=?",
            params![lab.root.to_str(), Uuid::new_v4().to_string()],
        )?;
        assert!(candidate().is_err());
        Ok(())
    }

    #[test]
    fn eligible_only_for_matching_native_threads_in_request_order() -> Result<()> {
        let lab = Lab::new()?;
        let a = peer();
        let b = peer();
        let c = peer();
        for (p, source) in [
            (a, "user"),
            (b, "hiai.desktop"),
            (c, "agent_created_thread"),
        ] {
            lab.add(p)?;
            lab.db.execute(
                "UPDATE threads SET thread_source=? WHERE id=?",
                params![source, p.id.to_string()],
            )?;
        }
        let agy = Peer {
            host: Host::Agy,
            ..a
        };
        let result = inspect_at(&lab.home, &lab.root, &[a, peer(), b, agy, c, a])?;
        use Presence::*;
        assert_eq!(
            result,
            [Eligible, Invalid, Eligible, Unknown, Eligible, Eligible]
        );
        lab.db.execute(
            "UPDATE threads SET cwd=? WHERE id=?",
            params![lab.home.to_str(), a.id.to_string()],
        )?;
        assert_eq!(lab.check(a), Invalid);
        lab.db.execute(
            "UPDATE threads SET archived=1 WHERE id=?",
            [b.id.to_string()],
        )?;
        lab.db.execute(
            "UPDATE threads SET archived_at=1 WHERE id=?",
            [c.id.to_string()],
        )?;
        assert_eq!(lab.check(b), Invalid);
        assert_eq!(lab.check(c), Invalid);
        Ok(())
    }

    #[test]
    fn never_offer_private_managed_spawned_attached_or_unrecognized_sources() -> Result<()> {
        let lab = Lab::new()?;
        for (sql, expected) in [
            (
                "UPDATE threads SET thread_source='hiai.team' WHERE id=?",
                Presence::Invalid,
            ),
            (
                "UPDATE threads SET agent_path='/root/child' WHERE id=?",
                Presence::Invalid,
            ),
            (
                "UPDATE threads SET attached_thread_parent_id='parent' WHERE id=?",
                Presence::Invalid,
            ),
            (
                "INSERT INTO thread_spawn_edges VALUES(?)",
                Presence::Invalid,
            ),
            (
                "UPDATE threads SET source='unknown' WHERE id=?",
                Presence::Unknown,
            ),
            (
                "UPDATE threads SET history_mode='future' WHERE id=?",
                Presence::Unknown,
            ),
        ] {
            let p = peer();
            lab.add(p)?;
            lab.db.execute(sql, [p.id.to_string()])?;
            assert_eq!(lab.check(p), expected, "{sql}");
        }
        lab.db.execute_batch("DROP TABLE thread_spawn_edges")?;
        assert_eq!(lab.check(peer()), Presence::Unknown);
        Ok(())
    }

    #[test]
    fn require_the_right_rollout_in_active_local_sessions_without_opening_it() -> Result<()> {
        let lab = Lab::new()?;
        let p = peer();
        let file = lab.add(p)?;
        let other = lab.add(peer())?;
        let foreign = lab.root.join(file.file_name().unwrap());
        fs::write(&foreign, b"different folder")?;
        for path in [
            &other,
            &foreign,
            &lab.home.join("sessions/../outside.jsonl"),
        ] {
            lab.db.execute(
                "UPDATE threads SET rollout_path=? WHERE id=?",
                params![path.to_str(), p.id.to_string()],
            )?;
            assert_eq!(lab.check(p), Presence::Invalid);
        }
        lab.db.execute(
            "UPDATE threads SET rollout_path=? WHERE id=?",
            params![file.to_str(), p.id.to_string()],
        )?;
        fs::remove_file(&file)?;
        assert_eq!(lab.check(p), Presence::Invalid);
        fs::write(&file, b"")?;
        assert_eq!(lab.check(p), Presence::Invalid);
        #[cfg(unix)]
        {
            fs::remove_file(&file)?;
            std::os::unix::fs::symlink(other, &file)?;
            assert_eq!(lab.check(p), Presence::Invalid);
        }
        Ok(())
    }

    #[test]
    fn a_revert_keeps_the_original_thread_id_not_the_rollout_suffix() {
        let id = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        let reverted = format!("rollout-2026-12-28T01-02-03-{id}_{next}.jsonl");
        assert!(named_for(&reverted, &id));
        assert!(!named_for(&reverted, &next));
        assert!(!named_for(&format!("rollout-{next}-{id}.jsonl"), &id));
    }

    #[test]
    fn queue_probe_is_exact_read_only_and_missing_does_not_mean_empty() -> Result<()> {
        let lab = Lab::new()?;
        let p = peer();
        let path = lab.home.join(QUEUE);
        assert!(queue_at(&lab.home, p).is_err());
        assert!(!path.exists());
        let q = Connection::open(&path)?;
        assert!(queue_at(&lab.home, p).is_err());
        q.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE queued_items(thread_id TEXT NOT NULL);",
        )?;
        assert!(!queue_at(&lab.home, p)?);
        q.execute(
            "INSERT INTO queued_items VALUES(?)",
            [peer().id.to_string()],
        )?;
        assert!(!queue_at(&lab.home, p)?);
        q.execute("INSERT INTO queued_items VALUES(?)", [p.id.to_string()])?;
        assert!(queue_at(&lab.home, p)?);
        assert_eq!(
            q.query_row("SELECT count(*) FROM queued_items", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        Ok(())
    }

    #[test]
    fn honor_live_wal_and_do_not_recreate_closed_sidecars() -> Result<()> {
        let lab = Lab::new()?;
        let p = peer();
        lab.add(p)?;
        lab.db
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")?;
        lab.db.execute("UPDATE threads SET archived=1", [])?;
        assert_eq!(lab.check(p), Presence::Invalid);
        lab.db.execute("UPDATE threads SET archived=0", [])?;
        drop(lab.db);
        let wal = lab.home.join(format!("{STATE}-wal"));
        let shm = lab.home.join(format!("{STATE}-shm"));
        assert!(!wal.exists() && !shm.exists());
        assert_eq!(
            inspect_at(&lab.home, &lab.root, &[p])?,
            [Presence::Eligible]
        );
        assert!(!wal.exists() && !shm.exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn advisory_reader_never_creates_changes_or_locks_writer_files() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let lab = Lab::new()?;
        let p = peer();
        let dir = lab.home.join("thread-writer-locks");
        fs::create_dir(&dir)?;
        let file = dir.join(format!("{}.lock", p.id));
        assert_eq!(writer_hint(&dir, p), Some(false));
        assert!(!file.exists());
        fs::write(&file, b"")?;
        assert_eq!(writer_hint(&dir, p), Some(false));
        {
            // Only the simulated writer acquires a lock, in the test home.
            let writer = fs::File::options().write(true).open(&file)?;
            writer.lock()?;
            assert_eq!(writer_hint(&dir, p), Some(true));
        }
        {
            let _writer = fs::File::options().write(true).share_mode(0).open(&file)?;
            assert_eq!(writer_hint(&dir, p), Some(true));
        }
        assert_eq!(writer_hint(&dir, p), Some(false));
        assert_eq!(file.metadata()?.len(), 0);
        Ok(())
    }
}
