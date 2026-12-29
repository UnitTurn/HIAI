//! One private SQLite ledger per assignment. A cursor and its finalized
//! observations commit together. No text, event IDs, shell arguments, account
//! information, project paths, or raw conversation identifiers are stored.
use super::{Member, Reading, Sample, Scope, now};
use crate::{global, identity::Host};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS usage_events(
    event BLOB PRIMARY KEY, at_ms INTEGER NOT NULL, turn BLOB, model TEXT NOT NULL,
    input INTEGER NOT NULL,cached INTEGER,output INTEGER NOT NULL,reasoning INTEGER,
    conflict INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS usage_date ON usage_events(at_ms);
CREATE TABLE IF NOT EXISTS progress(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),source TEXT NOT NULL,offset INTEGER NOT NULL,
    size INTEGER NOT NULL,modified INTEGER NOT NULL,skipped INTEGER NOT NULL
);";
const INSERT:&str="
INSERT INTO usage_events(event,at_ms,turn,model,input,cached,output,reasoning)
VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
ON CONFLICT(event) DO UPDATE SET conflict=1
WHERE conflict=0 AND (
 turn IS NOT excluded.turn OR model<>excluded.model OR input<>excluded.input
 OR cached IS NOT excluded.cached OR output<>excluded.output OR reasoning IS NOT excluded.reasoning)";
const MAX_LINE: usize = 4 * 1024 * 1024;
const CHUNK: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Row {
    pub at: i64,
    pub model: String,
    pub input: u64,
    pub cached: Option<u64>,
    pub output: u64,
    pub reasoning: Option<u64>,
    pub turn: Option<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Loaded {
    pub rows: Vec<Row>,
    pub partial: bool,
    pub changed: bool,
    pub has_evidence: bool,
    pub proof: Option<[u8; 32]>,
}

#[cfg(windows)]
fn identity(f: &File) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    // SAFETY: the handle belongs to f for the entire synchronous call.
    let mut data: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut data) } != 0
            && data.nNumberOfLinks == 1
            && data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "计量文件标识无效"
    );
    Ok(format!(
        "{}-{}-{}",
        data.dwVolumeSerialNumber, data.nFileIndexHigh, data.nFileIndexLow
    ))
}
#[cfg(unix)]
fn identity(f: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let md = f.metadata()?;
    ensure!(md.nlink() == 1, "计量文件不可使用硬链接");
    Ok(format!("{}-{}", md.dev(), md.ino()))
}
#[cfg(not(any(windows, unix)))]
fn identity(_: &File) -> Result<String> {
    anyhow::bail!("当前平台无可核验的文件标识")
}

fn source(path: &Path) -> Result<(File, String)> {
    global::check_existing(path, false)?;
    let mut opt = OpenOptions::new();
    opt.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opt.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opt.open(path)?;
    ensure!(file.metadata()?.is_file(), "无效的计量文件");
    let id = identity(&file)?;
    Ok((file, id))
}

fn ledger(path: &Path) -> Result<Connection> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let p = Path::new(&name);
        global::check_existing(p, false)?;
        if p.try_exists()? {
            source(p)?;
        }
    }
    let mut opt = OpenOptions::new();
    opt.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    match opt.open(path) {
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(4))?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

fn stamp(file: &File) -> Result<(u64, i64)> {
    let md = file.metadata()?;
    let time = md.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
    Ok((md.len(), i64::try_from(time)?))
}

fn digest(key: &str) -> Vec<u8> {
    Sha256::digest(key.as_bytes()).to_vec()
}

// A long tool result can span many buffers. Never allocate an unbounded
// line or interpret the middle of a line as a new record. Leave a partial
// last line uncommitted until its newline arrives.
fn line(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> Result<Option<u64>> {
    bytes.clear();
    let mut consumed = 0u64;
    loop {
        let buf = input.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let end = memchr::memchr(b'\n', buf);
        let take = end.map_or(buf.len(), |pos| pos + 1);
        let keep = take.min(MAX_LINE.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buf[..keep]);
        input.consume(take);
        consumed += take as u64;
        if end.is_some() {
            return Ok(Some(consumed));
        }
    }
}

fn save(st: &mut rusqlite::CachedStatement<'_>, s: Sample) -> Result<usize> {
    Ok(st.execute(params![
        digest(&s.key),
        s.at_ms,
        s.turn.as_deref().map(digest),
        s.model,
        s.input as i64,
        s.cached.map(|x| x as i64),
        s.output as i64,
        s.reasoning.map(|x| x as i64)
    ])?)
}

fn ingest(
    db: &mut Connection,
    file: &mut File,
    member: &Member,
    file_id: &str,
    valid: impl Fn() -> Result<()>,
) -> Result<bool> {
    let (size, modified) = stamp(file)?;
    ensure!(size <= i64::MAX as u64, "用量源过大");
    let mut changed = false;
    let mut bytes = Vec::new();
    let latest = now() + 300_000;
    loop {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev = tx
            .query_row(
                "SELECT source,offset,size,modified,skipped FROM progress WHERE singleton=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let mut pos = 0;
        let mut skipped = 0i64;
        if let Some((ref source, off, len, time, bad)) = prev {
            ensure!(off >= 0 && len >= off && bad >= 0, "无效的用量游标");
            if source == file_id && size < len as u64 && file.metadata()?.len() >= len as u64 {
                // Another worker may have committed a longer snapshot first.
                break;
            }
            if source == file_id && size == len as u64 && modified == time && off == len {
                break;
            }
            if source == file_id
                && size >= len as u64
                && !(size == len as u64 && modified != time && off == len)
            {
                pos = off as u64;
                skipped = bad;
                if pos != 0 {
                    file.seek(SeekFrom::Start(pos - 1))?;
                    let mut marker = [0u8];
                    file.read_exact(&mut marker)?;
                    if marker != *b"\n" {
                        pos = 0;
                        skipped = 0
                    }
                }
            }
        }
        let initial = pos;
        file.seek(SeekFrom::Start(pos))?;
        let mut input = BufReader::with_capacity(128 * 1024, file.take(size - pos));
        let mut st = tx.prepare_cached(INSERT)?;
        let mut more = false;
        while let Some(length) = line(&mut input, &mut bytes)? {
            pos += length;
            if length > MAX_LINE as u64 {
                if member.peer.host == Host::Agy
                    || memchr::memmem::find(&bytes[..512], b"token_usage_record").is_some()
                {
                    skipped += 1
                }
            } else {
                match member.parse(&bytes) {
                    Reading::Skip => (),
                    Reading::Invalid => skipped += 1,
                    Reading::Sample(s) if s.at_ms < member.bound => (),
                    Reading::Sample(s) if s.at_ms > latest => skipped += 1,
                    Reading::Sample(s) => changed |= save(&mut st, s)? > 0,
                }
            }
            if pos - initial >= CHUNK && pos < size {
                more = true;
                break;
            }
        }
        drop(st);
        valid()?;
        ensure!(file.metadata()?.len() >= size, "原会话用量文件正在替换");
        tx.execute(
            "INSERT OR REPLACE INTO progress(singleton,source,offset,size,modified,skipped)
                VALUES(1,?,?,?,?,?)",
            params![file_id, pos as i64, size as i64, modified, skipped],
        )?;
        tx.commit()?;
        if !more {
            break;
        }
    }
    Ok(changed)
}

fn rows(db: &Connection, after: i64, through: i64) -> Result<Loaded> {
    let partial: bool = db.query_row(
        "SELECT coalesce((SELECT skipped FROM progress WHERE singleton=1),0)>0
        OR EXISTS(SELECT 1 FROM usage_events WHERE conflict=1 AND at_ms BETWEEN ? AND ?)",
        [after, through],
        |r| r.get(0),
    )?;
    let mut st = db.prepare(
        "SELECT at_ms,model,input,cached,output,reasoning,turn FROM usage_events
        WHERE at_ms BETWEEN ?1 AND ?2 AND conflict=0 ORDER BY at_ms,event",
    )?;
    let mut output = Vec::new();
    for entry in st.query_map([after, through], |r| {
        Ok(Row {
            at: r.get(0)?,
            model: r.get(1)?,
            input: r.get::<_, i64>(2)? as u64,
            cached: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
            output: r.get::<_, i64>(4)? as u64,
            reasoning: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
            turn: r.get(6)?,
        })
    })? {
        let row = entry?;
        ensure!(
            super::model_ok(&row.model)
                && row.input <= super::MAX_SAFE
                && row.output <= super::MAX_SAFE
                && row.cached.is_none_or(|n| n <= super::MAX_SAFE)
                && row.reasoning.is_none_or(|n| n <= row.output),
            "用量记录字段无效"
        );
        output.push(row);
    }
    let has_evidence = !output.is_empty()
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage_events WHERE conflict=0 LIMIT 1)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
    Ok(Loaded {
        rows: output,
        partial,
        changed: false,
        has_evidence,
        proof: None,
    })
}

pub(super) fn collect(
    scope: &Scope,
    member: &Member,
    path: &Path,
    window: Option<(i64, i64)>,
) -> Result<Loaded> {
    // The watch map is a scheduling hint. Reacquire the exact assignment
    // and source before reading any bytes, even for a previously valid path.
    ensure!(
        member.registered && scope.roster()?.contains(member),
        "用量角色登记已变化"
    );
    let check_path = || -> Result<(Option<[u8; 32]>, Option<String>)> {
        if member.peer.host == Host::Codex {
            let (current, proof, id) = super::codex::checked_source(&scope.root, member.peer)?;
            ensure!(current == path, "用量来源已变化");
            Ok((proof, Some(id)))
        } else {
            ensure!(member.source(&scope.root)? == path, "用量来源已变化");
            Ok((None, None))
        }
    };
    let expected = check_path()?;
    let proof = expected.0;
    let (mut file, file_id) = source(path)?;
    ensure!(
        expected.1.as_ref().is_none_or(|id| id == &file_id),
        "计量文件已变化"
    );
    let dir = scope.directory()?;
    let mut key = member.namespace(&scope.grant);
    if let Some(evidence) = proof {
        // Separate this assignment's multi-root provenance from exact-cwd
        // history and from any replacement of the indexed file.
        let mut hash = Sha256::new();
        hash.update(key.as_bytes());
        hash.update(evidence);
        key = format!("{:x}", hash.finalize());
    }
    let mut db = ledger(&dir.join(format!("{key}.sqlite3")))?;
    let valid = || {
        ensure!(
            scope.roster()?.contains(member)
                && check_path()? == expected
                && (expected.1.is_some() || source(path)?.1 == file_id),
            "用量来源或角色已变化"
        );
        Ok(())
    };
    let changed = ingest(&mut db, &mut file, member, &file_id, valid)?;
    let mut ret = if let Some((from, until)) = window {
        let result = rows(&db, from.max(member.bound), until)?;
        // An unchanged cursor may have bypassed the ingest commit check.
        if proof.is_some() {
            valid()?;
        }
        result
    } else {
        Loaded::default()
    };
    ret.changed = changed;
    ret.proof = proof;
    Ok(ret)
}
