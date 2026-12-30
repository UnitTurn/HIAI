use super::*;
use crate::{global::Profile, native_roles, projects::Library, tasks::roster::Roster, team};

fn init(conn: &Connection) -> Result<()> {
    ensure!(!conn.is_autocommit(), "收件人快照必须与消息一起提交");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_direct_targets(
            message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            grant_id TEXT NOT NULL, recipient TEXT NOT NULL, binding TEXT NOT NULL,
            source TEXT NOT NULL, source_binding TEXT NOT NULL,
            wave TEXT, ready_ms INTEGER
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS hiai_direct_ready ON hiai_direct_targets(grant_id,binding,wave,ready_ms);"
    )?;
    Ok(())
}

// The sender can be a desktop role or this team's actual operator. Legacy,
// unregistered and managed mail keeps the pre-existing ID-only path.
pub(crate) fn pin(db: &Store, id: &str, from: Peer, to: Peer) -> Result<()> {
    if !matches!(to.host, Host::Codex | Host::Agy) {
        return Ok(());
    }
    let pins = native_roles::pins(&db.conn)?;
    let Some(target) = pins.iter().find(|p| p.peer == to) else {
        return Ok(());
    };
    // A CLI-only registration has no verified native origin. Do not let
    // a later hook retroactively turn that historical mail into inline text.
    let hooked = |p: Peer| {
        db.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host=? AND source='hook')",
            params![p.to_string(), p.host.as_str()],
            |r| r.get::<_, bool>(0),
        )
    };
    if !hooked(to)? || (from.host != Host::Operator && !hooked(from)?) {
        return Ok(());
    }
    let Some(grant) = Profile::discover()
        .ok()
        .and_then(|p| p.registered_id(&db.root))
    else {
        return Ok(());
    };
    let (role, token) = if from.host == Host::Operator && team::operator_id(db)? == Some(from) {
        ("operator".to_owned(), from.id.to_string())
    } else if let Some(source) = pins.iter().find(|p| p.peer == from) {
        (source.role.clone(), source.token.clone())
    } else {
        return Ok(());
    };
    init(&db.conn)?;
    db.conn.execute(
        "INSERT INTO hiai_direct_targets(message_id,grant_id,recipient,binding,source,source_binding) VALUES(?,?,?,?,?,?)",
        params![id,grant,target.role,target.token,role,token]
    )?;
    Ok(())
}

pub(crate) fn pin_notice(
    db: &Store,
    id: &str,
    grant: &str,
    role: &str,
    binding: &str,
    operator: Peer,
    wave: &str,
) -> Result<()> {
    init(&db.conn)?;
    db.conn.execute(
        "INSERT INTO hiai_direct_targets(message_id,grant_id,recipient,binding,source,source_binding,wave)
         VALUES(?,?,?,?,'operator',?,?)
         ON CONFLICT(message_id) DO UPDATE SET wave=excluded.wave
         WHERE grant_id=excluded.grant_id AND binding=excluded.binding AND source_binding=excluded.source_binding",
        params![id,grant,role,binding,operator.id.to_string(),wave]
    )?;
    Ok(())
}

pub(super) struct Scope {
    pub grant: String,
    pub roster: Roster,
    pub role: String,
    pub binding: String,
}

impl Scope {
    pub fn new(db: &Store, to: Peer) -> Result<Self> {
        ensure!(matches!(to.host, Host::Codex | Host::Agy), "非原生收件人");
        let grant = Profile::discover()?
            .registered_id(&db.root)
            .context("项目未登记")?;
        ensure!(
            Library::new(None)?.resolve(&grant)? == db.root,
            "项目登记失效"
        );
        let roster = Roster::load(db)?;
        let who = roster
            .eligible()
            .find(|p| !p.managed && p.address == to.to_string())
            .context("收件人绑定失效")?;
        let role = who.role.clone();
        let binding = who.binding.clone();
        Ok(Self {
            grant,
            roster,
            role,
            binding,
        })
    }

    pub fn sender(&self, db: &Store, id: &str, to: Peer) -> Result<String> {
        let (sender,role,binding):(String,String,String)=db.conn.query_row(
            "SELECT m.sender,d.source,d.source_binding FROM hiai_direct_targets d
             JOIN messages m ON m.id=d.message_id
             JOIN hiai_message_kinds k ON k.message_id=m.id
             JOIN hiai_native_roles p ON p.address=m.dest AND p.token=d.binding AND p.role=d.recipient
             WHERE d.message_id=? AND d.grant_id=? AND m.dest=? AND d.recipient=? AND d.binding=?
               AND m.seq>p.after_seq AND k.recipient_role=p.role AND k.silent=0 AND m.route<>'silent'
               AND (d.source='operator' OR EXISTS(SELECT 1 FROM hiai_native_roles a
                   WHERE a.address=m.sender AND a.role=d.source AND a.token=d.source_binding AND m.seq>a.after_seq))",
            params![id,self.grant,to.to_string(),self.role,self.binding],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        )?;
        let source = if role == "operator" {
            &self.roster.operator
        } else {
            self.roster
                .eligible()
                .find(|p| p.role == role && !p.managed)
                .context("发件绑定失效")?
        };
        ensure!(
            source.address == sender
                && source.binding == binding
                && uuid(&binding)
                && uuid(&self.binding),
            "消息归属已变化"
        );
        Ok(role)
    }
}

pub(super) fn pinned(db: &Store, id: &str) -> Result<bool> {
    Ok(exists(&db.conn, "hiai_direct_targets")?
        && db.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_direct_targets WHERE message_id=?)",
            [id],
            |r| r.get(0),
        )?)
}

pub(crate) fn check_reply(db: &Store, id: &str, peer: Peer) -> Result<()> {
    if pinned(db, id)? {
        Scope::new(db, peer)?
            .sender(db, id, peer)
            .context("不能回复旧项目或已换绑消息")?;
    }
    Ok(())
}
