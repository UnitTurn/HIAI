use crate::events::Lease;
use crate::identity::{Host, Peer};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub struct Store {
    pub root: PathBuf,
    pub(crate) conn: Connection,
}
#[derive(Debug, Serialize)]
pub struct Session {
    pub address: String,
    pub lifecycle: String,
    pub touched_ms: i64,
    pub source: String,
    pub unread: i64,
}
#[derive(Debug, Serialize)]
pub struct Message {
    pub id: String,
    pub sender: String,
    pub to: String,
    pub body: String,
    pub reply_to: Option<String>,
    pub created_ms: i64,
    pub route: String,
    pub noticed_ms: Option<i64>,
    pub read_ms: Option<i64>,
    pub reply_id: Option<String>,
}

pub struct Outgoing<'a> {
    pub from: Peer,
    pub to: Peer,
    pub body: &'a str,
    pub parent: Option<&'a str>,
    pub request_key: Option<&'a str>,
    pub wait: Duration,
    pub lease: Option<&'a Lease>,
    pub resume: Option<&'a str>,
}

const SELECT: &str =
    "SELECT m.id,m.sender,m.dest,m.body,m.parent,m.created,m.route,m.notice_at,m.read_at,
 (SELECT r.id FROM messages r WHERE r.parent=m.id) FROM messages m";
const AVAILABLE: &str = "NOT EXISTS(SELECT 1 FROM receivers w JOIN messages p ON w.role=p.id
    WHERE w.address=m.dest AND (p.id=m.parent OR (m.parent IS NULL AND p.sender=m.dest AND p.dest=m.sender AND p.seq<m.seq)))";

#[test]
fn reserve_before_native_push_and_release_after_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Store::open(tmp.path()).unwrap();
    let sender = Peer {
        host: Host::Codex,
        id: Uuid::new_v4(),
    };
    let dest = Peer {
        host: Host::Agy,
        id: Uuid::new_v4(),
    };
    for p in [sender, dest] {
        db.register(p, "present", "test").unwrap()
    }
    for finish in ["agentapi_accepted", "push_failed"] {
        let (m, _) = db
            .record(Outgoing {
                from: sender,
                to: dest,
                body: "msg",
                parent: None,
                request_key: None,
                wait: Duration::ZERO,
                lease: None,
                resume: None,
            })
            .unwrap();
        assert_eq!(db.plan(&m, dest, false).unwrap(), Route::Native);
        assert!(db.claim(dest, None, true).unwrap().unwrap().is_empty());
        db.finish_push(&m.id, finish).unwrap();
        let ids = db.claim(dest, None, true).unwrap().unwrap();
        assert_eq!(ids.contains(&m.id), finish == "push_failed");
    }
}

/// The database serializes receiver admission, dispatch routing and last-chance drain.
/// A dead process cannot suppress a new notification until its old timeout expires.
fn reap(tx: &Connection, root: &Path, peer: Peer) -> Result<()> {
    let addr = peer.to_string();
    let rows = tx
        .prepare("SELECT nonce,expires FROM receivers WHERE address=?")?
        .query_map([&addr], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (token, until) in rows {
        if until <= now() || !Lease::alive(root, peer, &token)? {
            tx.execute("DELETE FROM receivers WHERE nonce=?", [&token])?;
        }
    }
    tx.execute("UPDATE messages SET notice_at=NULL,route='delivery_unknown' WHERE dest=? AND route='pushing' AND notice_at<?",
          params![addr,now()-60_000])?;
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Route {
    Local(&'static str),
    Native,
}

fn decode(r: &Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        sender: r.get(1)?,
        to: r.get(2)?,
        body: r.get(3)?,
        reply_to: r.get(4)?,
        created_ms: r.get(5)?,
        route: r.get(6)?,
        noticed_ms: r.get(7)?,
        read_ms: r.get(8)?,
        reply_id: r.get(9)?,
    })
}

impl Store {
    /// Global hooks must never bootstrap a mailbox or run a migration.
    pub fn open_registered(root: &Path) -> Result<Self> {
        let path = root.join(".hiai/mail.sqlite3");
        ensure!(
            path.is_file() && !path.is_symlink(),
            "未找到已初始化的收件箱"
        );
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(4))?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(v == 2, "请先在项目中运行 hiai init 更新收件箱");
        Ok(Self {
            root: root.to_owned(),
            conn,
        })
    }

    pub fn inspect(root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("项目路径无效")?;
        let dir = root.join(".hiai");
        let path = dir.join("mail.sqlite3");
        ensure!(path.is_file(), "此目录尚未初始化 HIAI");
        ensure!(
            !dir.is_symlink()
                && !path.is_symlink()
                && dir.canonicalize()?.parent() == Some(root.as_path()),
            "收件箱路径不合法"
        );
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(Duration::from_secs(4))?;
        conn.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
        Ok(Self { root, conn })
    }

    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("项目路径无效")?;
        ensure!(root.is_dir(), "项目路径必须是目录");
        let dir = root.join(".hiai");
        ensure!(!dir.is_symlink(), "拒绝将 .hiai 指向符号链接");
        fs::create_dir_all(&dir)?;
        ensure!(
            dir.canonicalize()?.parent() == Some(root.as_path()),
            "状态目录超出项目"
        );
        if !dir.join(".gitignore").exists() {
            fs::write(dir.join(".gitignore"), "*\n")?;
        }
        let path = dir.join("mail.sqlite3");
        ensure!(!path.is_symlink(), "拒绝打开链接数据库");
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(4))?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(v <= 2, "数据库版本过新，请升级 HIAI");
        if v < 2 {
            conn.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")?;
            conn.execute_batch(include_str!("schema.sql"))?;
            conn.execute_batch("COMMIT")?;
        }
        Ok(Self { root, conn })
    }

    pub fn register(&self, peer: Peer, life: &str, source: &str) -> Result<()> {
        self.conn.execute("INSERT INTO peers(address,host,lifecycle,touched,source) VALUES (?1,?2,?3,?4,?5)
          ON CONFLICT(address) DO UPDATE SET touched=excluded.touched,
          lifecycle=CASE WHEN excluded.lifecycle='present' AND peers.lifecycle NOT IN ('ended','known')
                         THEN peers.lifecycle ELSE excluded.lifecycle END,
          source=CASE WHEN excluded.source='cli' AND peers.source='hook' THEN 'hook' ELSE excluded.source END",
          params![peer.to_string(),peer.host.as_str(),life,now(),source])?;
        Ok(())
    }
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let mut st=self.conn.prepare("SELECT address,lifecycle,touched,source,
         (SELECT COUNT(*) FROM messages WHERE dest=address AND read_at IS NULL) FROM peers ORDER BY touched DESC,address")?;
        Ok(st
            .query_map([], |r| {
                Ok(Session {
                    address: r.get(0)?,
                    lifecycle: r.get(1)?,
                    touched_ms: r.get(2)?,
                    source: r.get(3)?,
                    unread: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn state(&self, p: Peer) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT lifecycle FROM peers WHERE address=?",
                [p.to_string()],
                |r| r.get(0),
            )
            .optional()?)
    }
    /// A desktop PreInvocation is stronger evidence than an address saved by
    /// the CLI. Stop/End revoke it, and an abandoned active turn must expire.
    pub(crate) fn active_agy_hook(&self, peer: Peer) -> Result<bool> {
        let at = now();
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host='agy'
              AND source='hook' AND lifecycle='active' AND touched BETWEEN ? AND ?)",
            params![peer.to_string(), at - 30 * 60 * 1000, at],
            |r| r.get(0),
        )?)
    }
    pub fn resolve(&self, name: &str, me: Peer) -> Result<Peer> {
        if name.contains(':') {
            let p: Peer = name.parse()?;
            ensure!(p != me, "不允许给自己发消息");
            ensure!(self.state(p)?.is_some(), "该会话尚未在本项目登记");
            return Ok(p);
        }
        let Ok(host) = Host::parse(name) else {
            let p = crate::team::lookup(self, name)?;
            ensure!(p != me, "不允许给自己发消息");
            return Ok(p);
        };
        // Only native sessions can be addressed by a bare host. Use a single
        // snapshot of the optional tables and peers, and limit *after* excluding
        // pending, active, and retired team addresses (including legacy rows).
        let tx = self.conn.unchecked_transaction()?;
        let mut sql = String::from(
            "SELECT p.address FROM peers p WHERE p.host=? AND p.lifecycle<>'ended'
             AND p.address<>? AND p.source<>'team'",
        );
        for table in ["hiai_team_owned", "hiai_team_bindings"] {
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                [table],
                |r| r.get::<_, bool>(0),
            )? {
                sql.push_str(&format!(
                    " AND NOT EXISTS (SELECT 1 FROM {table} t WHERE t.address=p.address)"
                ));
            }
        }
        sql.push_str(" LIMIT 2");
        let matches = tx
            .prepare(&sql)?
            .query_map(params![host.as_str(), me.to_string()], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        match matches.as_slice() {
            [] => bail!(
                "找不到已登记的 {name} 会话。请在对应项目中启动宿主或让原会话运行 hiai whoami"
            ),
            [a] => a.parse(),
            _ => bail!("有多个 {name} 会话，请从 hiai peers 选择完整地址"),
        }
    }

    /// Store before sending. A repeated key never causes a second native wake.
    pub fn record(&mut self, d: Outgoing<'_>) -> Result<(Message, bool)> {
        ensure!(
            !d.body.trim().is_empty() && d.body.len() <= 16 * 1024 && !d.body.contains('\0'),
            "消息须为 1 到 16384 字节的非空文本"
        );
        ensure!(d.from != d.to, "不允许给自己发消息");
        if let Some(k) = d.request_key {
            ensure!(!k.is_empty() && k.len() <= 128, "无效去重键");
        }
        let src = d.from.to_string();
        let dst = d.to.to_string();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now();
        if let Some(parent) = d.parent {
            ensure!(tx.execute("UPDATE messages SET read_at=coalesce(read_at,?1) WHERE id=?2 AND sender=?3 AND dest=?4",
                params![ts,parent,dst,src])?==1,"不能回复此消息");
        }
        let existing = tx
            .query_row(
                &format!("{SELECT} WHERE (m.sender=?1 AND m.request_key=?2) OR m.parent=?3"),
                params![src, d.request_key, d.parent],
                decode,
            )
            .optional()?;
        let (msg, fresh) = if let Some(msg) = existing {
            ensure!(
                msg.to == dst
                    && msg.body == d.body
                    && msg.reply_to.as_deref() == d.parent
                    && msg.sender == src,
                "该去重键或原消息已有不同内容的投递，拒绝覆盖"
            );
            (msg, false)
        } else {
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO messages(id,sender,dest,body,parent,request_key,created)
                    VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![id, src, dst, d.body, d.parent, d.request_key, ts],
            )?;
            (
                tx.query_row(&format!("{SELECT} WHERE m.id=?"), [&id], decode)?,
                true,
            )
        };
        if let Some(lease) = d.lease {
            reap(&tx, &self.root, d.from)?;
            let n = tx.execute(
                "INSERT OR IGNORE INTO receivers(address,role,nonce,expires) VALUES(?,?,?,?)",
                params![
                    src,
                    d.resume.unwrap_or(&msg.id),
                    lease.nonce,
                    ts + d.wait.as_millis() as i64
                ],
            )?;
            ensure!(n == 1, "此消息已有等待者，未重复投递");
        }
        // The recipient's host call can block or fail before delivery::dispatch
        // emits its normal team event. Signal only newly committed team edges.
        // This optional UI hint must never cause a real send to fail.
        let announce = fresh
            && crate::team::present(&tx).unwrap_or(false)
            && tx.query_row(
                "WITH members(address) AS (
                   SELECT operator FROM hiai_team_runtime WHERE singleton=1
                   UNION ALL SELECT address FROM hiai_team_bindings WHERE active=1
                   UNION ALL SELECT address FROM hiai_native_roles
                 ) SELECT EXISTS(SELECT 1 FROM hiai_team_runtime WHERE singleton=1
                   AND root=?1 AND revision IS NOT NULL
                   AND ?2 IN (SELECT address FROM members) AND ?3 IN (SELECT address FROM members))",
                params![self.root.to_str(),src,dst],
                |r|r.get::<_,bool>(0),
            ).unwrap_or(false);
        tx.commit()?;
        if announce {
            let dir = self.root.join(".hiai");
            // Replace an empty marker, not message contents or an append-only log.
            if let Ok(tmp) = tempfile::NamedTempFile::new_in(&dir) {
                let _ = tmp.persist(dir.join("traffic.pulse"));
            }
        }
        Ok((msg, fresh))
    }

    pub fn get(&self, me: Peer, id: &str) -> Result<Message> {
        self.conn
            .query_row(
                &format!("{SELECT} WHERE m.id=?1 AND (m.sender=?2 OR m.dest=?2)"),
                params![id, me.to_string()],
                decode,
            )
            .optional()?
            .context("本会话没有此消息")
    }
    pub fn mark_read(&self, me: Peer, id: &str) -> Result<()> {
        ensure!(
            self.conn.execute(
                "UPDATE messages SET read_at=coalesce(read_at,?) WHERE id=? AND dest=?",
                params![now(), id, me.to_string()]
            )? == 1,
            "本会话不能签收此消息"
        );
        Ok(())
    }
    pub fn inbox(&self, me: Peer, all: bool) -> Result<Vec<Message>> {
        let clause = if all {
            "ORDER BY m.seq DESC"
        } else {
            "AND m.read_at IS NULL ORDER BY m.seq"
        };
        let mut st = self
            .conn
            .prepare(&format!("{SELECT} WHERE m.dest=? {clause} LIMIT 50"))?;
        Ok(st
            .query_map([me.to_string()], decode)?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn finish_push(&self, id: &str, route: &str) -> Result<()> {
        self.conn.execute("UPDATE messages SET route=?1,notice_at=CASE WHEN ?1='push_failed' THEN NULL ELSE notice_at END WHERE id=?2 AND route='pushing'",params![route,id])?;
        Ok(())
    }

    pub fn plan(&mut self, m: &Message, to: Peer, no_push: bool) -> Result<Route> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        reap(&tx, &self.root, to)?;
        let (seen, claimed): (bool, bool) = tx.query_row(
            "SELECT read_at IS NOT NULL, notice_at IS NOT NULL FROM messages WHERE id=?",
            [&m.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let waiting:bool=tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM receivers w JOIN messages p ON w.role=p.id
             WHERE w.address=?1 AND p.dest=?2 AND (p.id=?3 OR (?3 IS NULL AND p.seq<(SELECT seq FROM messages WHERE id=?4))))",
            params![m.to,m.sender,m.reply_to,m.id],|r|r.get(0))?;
        let hook: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM receivers WHERE address=? AND role='hook')",
            [&m.to],
            |r| r.get(0),
        )?;
        let state: String = tx.query_row(
            "SELECT lifecycle FROM peers WHERE address=?",
            [&m.to],
            |r| r.get(0),
        )?;
        let route = if seen {
            "read"
        } else if claimed {
            "hook_notice"
        } else if waiting {
            if m.reply_to.is_some() {
                "reply_signal"
            } else {
                "peer_signal"
            }
        } else if hook {
            "hook_signal"
        } else if no_push {
            "stored"
        } else if state == "ended" {
            "stored_offline"
        } else if to.host == Host::Operator {
            "operator_inbox"
        } else if to.host == Host::AgyCli {
            "hook_pending"
        } else {
            "pushing"
        };
        // Native and hook deliveries compete for the same atomically reserved notice.
        tx.execute("UPDATE messages SET route=?1, notice_at=CASE WHEN ?1='pushing' THEN ?2 ELSE notice_at END WHERE id=?3",params![route,now(),m.id])?;
        tx.commit()?;
        Ok(if route == "pushing" {
            Route::Native
        } else {
            Route::Local(route)
        })
    }

    pub fn close_turn(&mut self, peer: Peer, turn: Option<&str>) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let addr = peer.to_string();
        tx.execute(
            "DELETE FROM receivers WHERE address=? AND role='hook'",
            [&addr],
        )?;
        if let Some(t) = turn {
            tx.execute(
                "INSERT OR REPLACE INTO closed_turn(address,turn) VALUES(?,?)",
                params![addr, t],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn arm_hook(
        &mut self,
        peer: Peer,
        turn: Option<&str>,
        lease: &Lease,
        seconds: u64,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let addr = peer.to_string();
        // A delayed asynchronous callback from an already stopped turn must not rearm it.
        let closed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM closed_turn WHERE address=? AND turn=?)",
            params![addr, turn],
            |r| r.get(0),
        )?;
        if closed {
            return Ok(false);
        }
        tx.execute("INSERT OR IGNORE INTO peers(address,host,lifecycle,touched,source) VALUES(?1,?2,'active',?3,'hook')",params![addr,peer.host.as_str(),now()])?;
        reap(&tx, &self.root, peer)?;
        let n = tx.execute(
            "INSERT OR IGNORE INTO receivers(address,role,nonce,expires) VALUES(?,'hook',?,?)",
            params![addr, lease.nonce, now() + seconds as i64 * 1000],
        )?;
        tx.commit()?;
        Ok(n == 1)
    }

    pub fn release(&self, lease: &Lease) -> Result<()> {
        self.conn
            .execute("DELETE FROM receivers WHERE nonce=?", [&lease.nonce])?;
        Ok(())
    }

    /// An independent question from this peer can cross the original one.
    pub fn receive(
        &mut self,
        me: Peer,
        request: &Message,
        lease: &Lease,
        last: bool,
    ) -> Result<Option<Message>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hit = tx
            .query_row(
                &format!(
                    "{SELECT} WHERE m.dest=?1 AND m.sender=?2 AND
              (m.parent=?3 OR (m.parent IS NULL AND m.seq>(SELECT seq FROM messages WHERE id=?3)
                 AND m.read_at IS NULL AND m.notice_at IS NULL))
              ORDER BY m.parent IS NULL,m.seq LIMIT 1"
                ),
                params![me.to_string(), request.to, request.id],
                decode,
            )
            .optional()?;
        if let Some(m) = &hit {
            tx.execute(
                "UPDATE messages SET read_at=coalesce(read_at,?1) WHERE id=?2",
                params![now(), m.id],
            )?;
        }
        if hit.is_some() || last {
            tx.execute("DELETE FROM receivers WHERE nonce=?", [&lease.nonce])?;
        }
        tx.commit()?;
        Ok(hit)
    }

    // Some(empty) ends the wait, None means wait for another OS event.
    pub fn claim(
        &mut self,
        me: Peer,
        watch: Option<&Lease>,
        last: bool,
    ) -> Result<Option<Vec<String>>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let addr = me.to_string();
        if let Some(lease) = watch {
            let owns: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM receivers WHERE address=? AND nonce=?)",
                params![addr, lease.nonce],
                |r| r.get(0),
            )?;
            if !owns {
                return Ok(Some(vec![]));
            }
        }
        reap(&tx, &self.root, me)?;
        let ids: Vec<String> = {
            let mut stmt=tx.prepare(&format!("SELECT id FROM messages m WHERE m.dest=?1 AND m.read_at IS NULL AND m.notice_at IS NULL AND {AVAILABLE} ORDER BY m.seq LIMIT 16"))?;
            stmt.query_map([addr], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let ts = now();
        for id in &ids {
            tx.execute(
                "UPDATE messages SET notice_at=? WHERE id=?",
                params![ts, id],
            )?;
        }
        if let Some(lease) = watch
            && (!ids.is_empty() || last)
        {
            tx.execute("DELETE FROM receivers WHERE nonce=?", [&lease.nonce])?;
        }
        tx.commit()?;
        Ok((!ids.is_empty() || last).then_some(ids))
    }
}
