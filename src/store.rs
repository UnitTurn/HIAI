use crate::events::Lease;
use crate::identity::{Host, Peer};
use crate::intent::{self, Kind};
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

// A desktop whose provenance was verified in a mixed environment may use
// its existing assignment. It must never acquire or refresh one by sending.
enum SenderPolicy<'a> {
    Internal,
    RegisterCli,
    VerifiedRole(&'a str),
}
#[derive(Debug, Serialize)]
pub struct Session {
    pub address: String,
    pub lifecycle: String,
    pub touched_ms: i64,
    pub source: String,
    pub unread: i64,
    pub silent_unread: i64,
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
    pub kind: Kind,
    pub silent: bool,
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

// A read-only v2 mailbox may not have received any classified messages yet.
fn selection(conn: &Connection) -> rusqlite::Result<String> {
    let tail = if intent::installed(conn)? {
        "k.kind,k.silent FROM messages m LEFT JOIN hiai_message_kinds k ON k.message_id=m.id"
    } else {
        "NULL,NULL FROM messages m"
    };
    Ok(format!(
        "SELECT m.id,m.sender,m.dest,m.body,m.parent,m.created,m.route,m.notice_at,m.read_at,
         (SELECT r.id FROM messages r WHERE r.parent=m.id),{tail}"
    ))
}

pub(crate) const AVAILABLE: &str = "m.route<>'silent' AND NOT EXISTS(SELECT 1 FROM receivers w JOIN messages p ON w.role=p.id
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
pub(crate) fn reap(tx: &Connection, root: &Path, peer: Peer) -> Result<()> {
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
    // After a crash the native host may already have accepted the notice.
    // Preserve its reservation: an unknown outcome is not permission to retry.
    tx.execute("UPDATE messages SET route='delivery_unknown' WHERE dest=? AND route IN ('pushing','steering','waking') AND notice_at<?",
          params![addr,now()-60_000])?;
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Route {
    Local(&'static str),
    Native,
    Active(crate::codex_turn::Turn),
    Wake,
}

fn decode(r: &Row<'_>) -> rusqlite::Result<Message> {
    let reply_to: Option<String> = r.get(4)?;
    let route: String = r.get(6)?;
    let silent = route == "silent" || r.get::<_, Option<bool>>(11)?.unwrap_or(false);
    let kind = r
        .get::<_, Option<Kind>>(10)?
        .unwrap_or_else(|| Kind::legacy(reply_to.as_deref()));
    Ok(Message {
        id: r.get(0)?,
        sender: r.get(1)?,
        to: r.get(2)?,
        body: r.get(3)?,
        reply_to,
        created_ms: r.get(5)?,
        route,
        noticed_ms: if silent { None } else { r.get(7)? },
        read_ms: r.get(8)?,
        reply_id: r.get(9)?,
        kind,
        silent,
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
            intent::ensure_schema(&conn)?;
            conn.execute_batch("COMMIT")?;
        }
        Ok(Self { root, conn })
    }

    pub fn register(&self, peer: Peer, life: &str, source: &str) -> Result<()> {
        Self::register_in(&self.conn, peer, life, source)
    }
    pub(crate) fn register_in(
        conn: &Connection,
        peer: Peer,
        life: &str,
        source: &str,
    ) -> Result<()> {
        conn.execute("INSERT INTO peers(address,host,lifecycle,touched,source) VALUES (?1,?2,?3,?4,?5)
          ON CONFLICT(address) DO UPDATE SET touched=excluded.touched,
          lifecycle=CASE WHEN excluded.lifecycle='present' AND peers.lifecycle NOT IN ('ended','known')
                         THEN peers.lifecycle ELSE excluded.lifecycle END,
          source=CASE WHEN excluded.source='cli' AND peers.source='hook' THEN 'hook' ELSE excluded.source END",
          params![peer.to_string(),peer.host.as_str(),life,now(),source])?;
        Ok(())
    }
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let mut st = self.conn.prepare(
            "SELECT address,lifecycle,touched,source,
         (SELECT COUNT(*) FROM messages WHERE dest=address AND read_at IS NULL AND route<>'silent'),
         (SELECT COUNT(*) FROM messages WHERE dest=address AND read_at IS NULL AND route='silent')
         FROM peers ORDER BY touched DESC,address",
        )?;
        Ok(st
            .query_map([], |r| {
                Ok(Session {
                    address: r.get(0)?,
                    lifecycle: r.get(1)?,
                    touched_ms: r.get(2)?,
                    source: r.get(3)?,
                    unread: r.get(4)?,
                    silent_unread: r.get(5)?,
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
            "SELECT p.address,p.lifecycle FROM peers p WHERE p.host=?
             AND (p.lifecycle<>'ended' OR (p.host='codex' AND p.source='hook'))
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
        let rows = tx
            .prepare(&sql)?
            .query_map(params![host.as_str(), me.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let peers = rows
            .iter()
            .map(|(a, _)| a.parse::<Peer>())
            .collect::<Result<Vec<_>>>()?;
        let observed = crate::codex_status::observe_many(&self.root, &tx, &peers)?;
        let matches = rows
            .into_iter()
            .zip(observed)
            .filter_map(|((address, life), state)| {
                (state.display(&life) != "ended").then_some(address)
            })
            .take(2)
            .collect::<Vec<_>>();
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
        let kind = Kind::legacy(d.parent);
        self.record_inner(d, SenderPolicy::Internal, kind, false)
    }

    /// A verified sender's initial registration and the first message share
    /// one commit. Avoid serializing every concurrent send on an extra fsync.
    pub(crate) fn record_cli(&mut self, d: Outgoing<'_>) -> Result<(Message, bool)> {
        let kind = Kind::legacy(d.parent);
        self.record_inner(d, SenderPolicy::RegisterCli, kind, false)
    }

    pub(crate) fn record_classified(
        &mut self,
        d: Outgoing<'_>,
        kind: Kind,
        silent: bool,
    ) -> Result<(Message, bool)> {
        if !silent && kind == Kind::legacy(d.parent) {
            return self.record_cli(d);
        }
        self.record_inner(d, SenderPolicy::RegisterCli, kind, silent)
    }

    /// Additional authorization for initiating a role message. The caller
    /// must already have verified the exact desktop, host IDs and project.
    /// Resolve only canonical role names from this published roster. Never
    /// fall back to title, host, address, or a stored managed assignment.
    pub(crate) fn verified_role(&self, from: Peer, role: &str) -> Result<Peer> {
        use crate::{global::Profile, native_roles, routing, team};
        let name = role
            .strip_prefix('@')
            .filter(|s| !s.is_empty())
            .context("双宿主主动发信必须指定 @角色名")?;
        ensure!(
            from.host == Host::Agy && self.active_agy_hook(from)? && !team::managed(self, from)?,
            "AGY 原会话的活动登记已失效"
        );
        ensure!(
            routing::from_dir(&std::env::current_dir()?).as_deref() == Some(self.root.as_path()),
            "当前工作目录与 AGY 登记项目不一致"
        );
        let profile = Profile::discover()?;
        ensure!(
            profile.checked_root(&self.root)? == self.root
                && profile.registered_id(&self.root).is_some(),
            "双宿主主动发信要求当前用户已登记此项目"
        );
        let (spec, _) = team::require_active(self)?;
        let pins = native_roles::pins(&self.conn)?;
        let sender = spec
            .members
            .iter()
            .find(|member| {
                native_roles::matching(&pins, member).is_some_and(|pin| pin.peer == from)
            })
            .context("AGY 发送人须为当前团队已绑定的桌面角色")?;
        let recipient = spec
            .members
            .iter()
            .find(|member| member.role == name)
            .context("收件人必须使用当前团队的准确 @角色名")?;
        let to = native_roles::matching(&pins, recipient)
            .context("收件角色尚未绑定原会话")?
            .peer;
        ensure!(
            from != to && matches!(to.host, Host::Agy | Host::Codex) && !team::managed(self, to)?,
            "只允许发给同项目的其他已绑定桌面角色"
        );
        native_roles::validate_bound(&self.root, &self.conn, sender, from)?;
        native_roles::validate_bound(&self.root, &self.conn, recipient, to)?;
        Ok(to)
    }

    pub(crate) fn record_verified(
        &mut self,
        d: Outgoing<'_>,
        kind: Kind,
        silent: bool,
        role: &str,
    ) -> Result<(Message, bool)> {
        ensure!(
            d.parent.is_none() && d.resume.is_none(),
            "主动发信不能替代回复"
        );
        // Only hold the enrollment lock through the immutable mailbox write.
        // An ask may then wait without blocking unrelated background delivery.
        let _enrollment = crate::global::enrollment_lock(&self.root)?;
        self.record_inner(d, SenderPolicy::VerifiedRole(role), kind, silent)
    }

    // Resolve the effective recipient under the message's own write transaction.
    // Never attribute an old message to whoever owns this address later.
    fn recipient_role(&self, to: Peer) -> Result<Option<String>> {
        if to.host == Host::Operator || !crate::team::present(&self.conn)? {
            return Ok(None);
        }
        if let Some(binding) = crate::team_registry::by_peer(&self.conn, to)? {
            if !binding.active {
                return Ok(None);
            }
            let (spec, _) = crate::team::require_active(self)?;
            return Ok(spec
                .members
                .contains(&binding.member)
                .then_some(binding.member.role));
        }
        Ok(crate::native_roles::active_member(self, to)?.map(|m| m.role))
    }

    fn record_inner(
        &mut self,
        d: Outgoing<'_>,
        policy: SenderPolicy<'_>,
        kind: Kind,
        silent: bool,
    ) -> Result<(Message, bool)> {
        ensure!(
            !d.body.trim().is_empty() && d.body.len() <= 16 * 1024 && !d.body.contains('\0'),
            "消息须为 1 到 16384 字节的非空文本"
        );
        ensure!(d.from != d.to, "不允许给自己发消息");
        ensure!(
            !silent
                || (d.parent.is_none()
                    && d.wait.is_zero()
                    && d.lease.is_none()
                    && d.resume.is_none()),
            "静默消息不能作为回复或等待请求"
        );
        if let Some(k) = d.request_key {
            ensure!(!k.is_empty() && k.len() <= 128, "无效去重键");
        }
        let src = d.from.to_string();
        let dst = d.to.to_string();
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let SenderPolicy::VerifiedRole(role) = policy {
            // Standard input or the SQLite writer lock can outlive a hook.
            // Recheck at commit time, including duplicate-key submissions.
            ensure!(
                self.verified_role(d.from, role)? == d.to,
                "收件角色绑定发生变化"
            );
        }
        let ts = now();
        if let Some(parent) = d.parent {
            crate::direct::check_reply(self, parent, d.from)?;
            ensure!(tx.execute("UPDATE messages SET read_at=coalesce(read_at,?1) WHERE id=?2 AND sender=?3 AND dest=?4",
                params![ts,parent,dst,src])?==1,"不能回复此消息");
        }
        let existing = tx
            .query_row(
                &format!(
                    "{} WHERE (m.sender=?1 AND m.request_key=?2) OR m.parent=?3
                          ORDER BY (m.request_key=?2) DESC LIMIT 1",
                    selection(&tx)?
                ),
                params![src, d.request_key, d.parent],
                decode,
            )
            .optional()?;
        let (msg, fresh) = if let Some(msg) = existing {
            ensure!(
                msg.to == dst
                    && msg.body == d.body
                    && msg.reply_to.as_deref() == d.parent
                    && msg.sender == src
                    && msg.kind == kind
                    && msg.silent == silent,
                "该去重键或原消息已有不同内容、类型或通知方式的投递，拒绝覆盖"
            );
            (msg, false)
        } else {
            if matches!(policy, SenderPolicy::RegisterCli)
                && d.parent.is_none()
                && d.from.host != Host::Operator
            {
                Self::register_in(&tx, d.from, "present", "cli")?;
            }
            let id = Uuid::new_v4().to_string();
            // Reserve the notice at insertion, before a foreground or old
            // background hook can see the row. Zero is not a delivered notice.
            tx.execute(
                "INSERT INTO messages(id,sender,dest,body,parent,request_key,created,route,notice_at)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![id, src, dst, d.body, d.parent, d.request_key, ts,
                    if silent { "silent" } else { "stored" }, silent.then_some(0i64)],
            )?;
            let role = self.recipient_role(d.to).unwrap_or(None);
            intent::ensure_schema(&tx)?;
            tx.execute(
                "INSERT INTO hiai_message_kinds(message_id,kind,silent,recipient_role) VALUES(?,?,?,?)",
                params![id, kind.as_str(), silent, role],
            )?;
            if !silent && role.is_some() {
                crate::direct::pin(self, &id, d.from, d.to)?;
            }
            (
                tx.query_row(&format!("{} WHERE m.id=?", selection(&tx)?), [&id], decode)?,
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
            self.traffic_changed();
        }
        Ok((msg, fresh))
    }

    // Wake local views only after a successful commit. Never publish mail
    // contents or let a failed UI notification roll back a mailbox receipt.
    pub(crate) fn traffic_changed(&self) {
        let dir = self.root.join(".hiai");
        if let Ok(tmp) = tempfile::NamedTempFile::new_in(&dir) {
            let _ = tmp.persist(dir.join("traffic.pulse"));
        }
    }

    pub fn get(&self, me: Peer, id: &str) -> Result<Message> {
        self.conn
            .query_row(
                &format!(
                    "{} WHERE m.id=?1 AND (m.sender=?2 OR m.dest=?2)",
                    selection(&self.conn)?
                ),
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
        if self.conn.is_autocommit() {
            self.traffic_changed();
        }
        Ok(())
    }
    pub fn inbox(&self, me: Peer, all: bool) -> Result<Vec<Message>> {
        let clause = if all {
            "ORDER BY m.seq DESC"
        } else {
            "AND m.route<>'silent' AND m.read_at IS NULL ORDER BY m.seq"
        };
        self.inbox_rows(me, clause)
    }
    fn inbox_rows(&self, me: Peer, clause: &str) -> Result<Vec<Message>> {
        let mut st = self.conn.prepare(&format!(
            "{} WHERE m.dest=? {clause} LIMIT 50",
            selection(&self.conn)?
        ))?;
        Ok(st
            .query_map([me.to_string()], decode)?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Select and acknowledge together, including for an ordinary inbox.
    /// Return the previous read flags so only new receipts emit team events.
    pub fn accept_inbox(&self, me: Peer, all: bool, only: &[Uuid]) -> Result<Vec<Message>> {
        self.accept(me, || {
            if only.is_empty() {
                self.inbox(me, all)
            } else {
                self.noticed(me, only)
            }
        })
    }

    pub(crate) fn silent_inbox(&self, me: Peer, peek: bool) -> Result<Vec<Message>> {
        let read = || {
            self.inbox_rows(
                me,
                "AND m.route='silent' AND m.read_at IS NULL ORDER BY m.seq",
            )
        };
        if peek { read() } else { self.accept(me, read) }
    }

    fn accept(
        &self,
        me: Peer,
        read: impl FnOnce() -> Result<Vec<Message>>,
    ) -> Result<Vec<Message>> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let rows = read()?;
        for row in rows.iter().filter(|m| m.read_ms.is_none()) {
            self.mark_read(me, &row.id)?;
        }
        tx.commit()?;
        if rows.iter().any(|m| m.read_ms.is_none()) {
            self.traffic_changed();
        }
        Ok(rows)
    }
    fn noticed(&self, me: Peer, ids: &[Uuid]) -> Result<Vec<Message>> {
        ensure!((1..=50).contains(&ids.len()), "单批通知限 1 至 50 条");
        let keys = ids.iter().map(Uuid::to_string).collect::<Vec<_>>();
        let mut st = self.conn.prepare(&format!(
            "{} WHERE m.dest=?1 AND m.read_at IS NULL AND m.notice_at>0 AND m.route<>'silent'
             AND m.id IN (SELECT value FROM json_each(?2)) ORDER BY m.seq",
            selection(&self.conn)?
        ))?;
        Ok(st
            .query_map(
                params![me.to_string(), serde_json::to_string(&keys)?],
                decode,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn finish_push(&self, id: &str, route: &str) -> Result<()> {
        if self.conn.execute("UPDATE messages SET route=?1,notice_at=CASE WHEN ?1='push_failed' THEN NULL ELSE notice_at END WHERE id=?2 AND route='pushing'",params![route,id])? == 1 {
            self.traffic_changed();
        }
        Ok(())
    }

    pub fn plan(&mut self, m: &Message, to: Peer, no_push: bool) -> Result<Route> {
        if m.silent {
            return Ok(Route::Local("silent"));
        }
        // Filesystem and host-index reads belong outside the writer lock.
        // Re-read live activity below, and revalidate wake eligibility just
        // before either native command. A stale hint cannot authorize a wake.
        let observed = if !no_push && to.host == Host::Codex {
            crate::codex_status::observe(&self.root, &self.conn, to)?
        } else {
            crate::codex_status::Observation::Unchanged
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        reap(&tx, &self.root, to)?;
        let (seen, claimed, previous, available): (bool, bool, String, bool) = tx.query_row(
            &format!(
                "SELECT read_at IS NOT NULL, notice_at IS NOT NULL, route, {AVAILABLE}
                FROM messages m WHERE id=? AND dest=?"
            ),
            params![m.id, to.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        if previous == "silent" {
            return Ok(Route::Local("silent"));
        }
        if claimed {
            // A concurrent hook or a previous native submission owns this
            // notice. Never rewrite its receipt on a late preflight return.
            tx.commit()?;
            return Ok(Route::Local(match previous.as_str() {
                "delivery_unknown" => "delivery_unknown",
                "steering" => "steering",
                "pushing" => "pushing",
                "waking" => "waking",
                "wake_queued" => "wake_queued",
                "codex_resumed" => "codex_resumed",
                "wake_attention" => "wake_attention",
                "codex_steered" => "codex_steered",
                "codex_queued" => "codex_queued",
                "agentapi_accepted" => "agentapi_accepted",
                _ if seen => "read",
                _ => "hook_notice",
            }));
        }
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
        let mut current = None;
        let route = if seen {
            "read"
        } else if !available {
            if m.reply_to.is_some() {
                "reply_signal"
            } else {
                "peer_signal"
            }
        } else if hook {
            "hook_signal"
        } else if no_push {
            "stored"
        } else if to.host == Host::Codex && matches!(state.as_str(), "ended" | "present" | "idle") {
            crate::wake::reserve(&self.root, &tx, to, &m.id, &state, observed)?
        } else if state == "ended" {
            "stored_offline"
        } else if to.host == Host::Operator {
            "operator_inbox"
        } else if to.host == Host::AgyCli {
            "hook_pending"
        } else if to.host == Host::Codex
            && state == "active"
            && let Some(turn) = crate::codex_turn::current(&tx, to)?
        {
            // A hook may consume this row during the read-only host probe.
            // The last pre-write check will then refuse the native steer.
            current = Some(turn);
            "hook_pending"
        } else {
            "pushing"
        };
        // Native and hook deliveries compete for the same atomically reserved notice.
        tx.execute("UPDATE messages SET route=?1, notice_at=CASE WHEN ?1 IN ('pushing','waking') THEN ?2 ELSE notice_at END WHERE id=?3",params![route,now(),m.id])?;
        tx.commit()?;
        Ok(if let Some(turn) = current {
            Route::Active(turn)
        } else if route == "waking" {
            Route::Wake
        } else if route == "pushing" {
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
        global: bool,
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
        if !crate::codex_turn::arm(&tx, peer, turn, global)? {
            return Ok(false);
        }
        reap(&tx, &self.root, peer)?;
        // Leave a short grace period for the last OS timeout callback.
        // A dead owner is still detected immediately by its lease file.
        let n = tx.execute(
            "INSERT OR IGNORE INTO receivers(address,role,nonce,expires) VALUES(?,'hook',?,?)",
            params![addr, lease.nonce, now() + seconds as i64 * 1000 + 1000],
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
                    "{} WHERE m.dest=?1 AND m.sender=?2 AND m.route<>'silent' AND
              (m.parent=?3 OR (m.parent IS NULL AND m.seq>(SELECT seq FROM messages WHERE id=?3)
                 AND m.read_at IS NULL AND m.notice_at IS NULL))
              ORDER BY m.parent IS NULL,m.seq LIMIT 1",
                    selection(&tx)?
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
        if hit.is_some() {
            self.traffic_changed();
        }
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
        reap(&tx, &self.root, me)?;
        if let Some(lease) = watch {
            let owns: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM receivers WHERE address=? AND nonce=?)",
                params![addr, lease.nonce],
                |r| r.get(0),
            )?;
            if !owns {
                tx.commit()?;
                return Ok(Some(vec![]));
            }
        }
        let ids = Self::take_pending(&tx, me)?;
        if let Some(lease) = watch
            && (!ids.is_empty() || last)
        {
            tx.execute("DELETE FROM receivers WHERE nonce=?", [&lease.nonce])?;
        }
        tx.commit()?;
        if !ids.is_empty() {
            self.traffic_changed();
        }
        Ok((!ids.is_empty() || last).then_some(ids))
    }
    /// Called only under an IMMEDIATE transaction, shared by foreground and
    /// asynchronous hooks. A batch must fit one inbox invocation.
    pub(crate) fn take_pending(tx: &rusqlite::Transaction<'_>, me: Peer) -> Result<Vec<String>> {
        Self::take_window(tx, me, crate::direct::MAX_ITEMS)
    }

    /// A final Stop can be the last callback of this turn. Preserve the
    /// original inbox window; the hook emits bounded references after the
    /// first rich page, without a second wake or waiting for another send.
    pub(crate) fn take_stop_pending(
        tx: &rusqlite::Transaction<'_>,
        me: Peer,
    ) -> Result<Vec<String>> {
        ensure!(me.host == Host::Codex, "仅 Codex 结束钩子可领取收尾窗口");
        Self::take_window(tx, me, crate::direct::STOP_WINDOW)
    }

    fn take_window(tx: &rusqlite::Transaction<'_>, me: Peer, limit: usize) -> Result<Vec<String>> {
        let mut stmt=tx.prepare(&format!("SELECT id FROM messages m WHERE m.dest=?1 AND m.read_at IS NULL AND m.notice_at IS NULL AND {AVAILABLE} ORDER BY m.seq LIMIT ?2"))?;
        let ids = stmt
            .query_map(params![me.to_string(), limit as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let ts = now();
        for id in &ids {
            tx.execute("UPDATE messages SET notice_at=?,route=CASE
                WHEN route IN ('hook_pending','stored','push_failed','retry_pending','wake_pending','wake_deferred') THEN 'hook_notice' ELSE route END
                WHERE id=? AND notice_at IS NULL", params![ts,id])?;
        }
        Ok(ids)
    }
}
