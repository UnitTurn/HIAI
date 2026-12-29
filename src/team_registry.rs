//! One project, one published roster. Parsing and lookups never modify the mailbox.
use crate::identity::{Host, Peer};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize, Serializer};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::Read,
    path::Path,
};

const MAX_SPEC_BYTES: usize = 256 * 1024;
const MAX_INSTRUCTIONS_BYTES: usize = 12 * 1024;
const RESERVED: &[&str] = &[
    "codex",
    "agy",
    "agy-cli",
    "hiai",
    "operator",
    "操作员",
    "system",
    "user",
    "self",
    "me",
    "all",
    "everyone",
    "broadcast",
];

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Spec {
    pub name: String,
    pub members: Vec<Member>,
}

/// Portable startup preference. Actual addresses are always project-local.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provision {
    #[default]
    Managed,
    Desktop,
    Existing,
}
impl Provision {
    fn default_mode(&self) -> bool {
        *self == Self::Managed
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Member {
    pub role: String,
    pub title: String,
    pub harness: Host,
    pub instructions: String,
    // Preserve v0.4 signatures for old manifests and ordinary managed slots.
    #[serde(skip_serializing_if = "Provision::default_mode")]
    pub provision: Provision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Binding {
    pub member: Member,
    #[serde(serialize_with = "peer_as_address")]
    pub peer: Peer,
    pub verified_ms: i64,
    pub active: bool,
}

fn peer_as_address<S: Serializer>(peer: &Peer, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(peer)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    team: Team,
    members: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Team {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    role: String,
    title: Option<String>,
    harness: String,
    instructions: String,
    #[serde(default)]
    mode: Provision,
    #[serde(default)]
    skills: Vec<String>,
    capacity: Option<u8>,
}

// Routing preferences are deliberately separate from the signed role spec.
// Changing a capability never grants a new identity or changes a handshake.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Declaration {
    pub skills: Vec<String>,
    pub capacity: Option<u8>,
}
pub(crate) type Declarations = std::collections::BTreeMap<String, Declaration>;

pub fn load(root: &Path) -> Result<Spec> {
    load_declared(root).map(|(spec, _)| spec)
}

pub(crate) fn load_declared(root: &Path) -> Result<(Spec, Declarations)> {
    let path = root.join("team.toml");
    let meta = fs::symlink_metadata(&path).context("未找到或无法访问项目的 team.toml")?;
    ensure!(meta.is_file(), "team.toml 必须是普通文件");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "team.toml 不可为重解析点"
        );
    }
    let mut text = String::new();
    File::open(&path)?
        .take((MAX_SPEC_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .context("team.toml 必须是 UTF-8 文本")?;
    parse_declared(&text)
}

pub fn parse(text: &str) -> Result<Spec> {
    parse_declared(text).map(|(spec, _)| spec)
}

fn parse_declared(text: &str) -> Result<(Spec, Declarations)> {
    ensure!(text.len() <= MAX_SPEC_BYTES, "team.toml 不得超过 256 KiB");
    let manifest: Manifest = toml::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| anyhow::anyhow!("team.toml 格式错误：{}", e.message()))?;
    ensure!(manifest.version == 1, "仅支持 team.toml version = 1");
    let mut members = Vec::with_capacity(manifest.members.len());
    let mut declared = Declarations::new();
    for entry in manifest.members {
        if !entry.skills.is_empty() || entry.capacity.is_some() {
            ensure!(
                entry.capacity.is_none_or(|n| (1..=64).contains(&n)),
                "capacity 须为 1 到 64 的整数"
            );
            let skills = crate::capabilities::normalize(&entry.skills)?;
            declared.insert(
                entry.role.clone(),
                Declaration {
                    skills,
                    capacity: entry.capacity,
                },
            );
        }
        // AGY's managed adapter uses the CLI. The desktop adapter uses Host::Agy.
        let harness = match entry.harness.as_str() {
            "codex" => Host::Codex,
            "agy" | "agy-cli" => Host::AgyCli,
            _ => anyhow::bail!("harness 必须为 codex、agy 或 agy-cli"),
        };
        members.push(Member {
            title: entry.title.unwrap_or_else(|| entry.role.clone()),
            role: entry.role,
            harness,
            instructions: entry.instructions,
            provision: entry.mode,
        });
    }
    let spec = Spec {
        name: manifest.team.name,
        members,
    };
    validate(&spec)?;
    Ok((spec, declared))
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.chars().count() <= 128
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(c,
            '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

/// Fold full-width ASCII, then lowercase for routing and collision checks.
/// The original spelling is retained in the manifest and in SQLite.
fn alias_key(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from((c as u32 - 0xfee0) as u8),
            _ => c,
        })
        .collect::<String>()
        .to_lowercase()
}

fn validate(spec: &Spec) -> Result<()> {
    ensure!(
        label(&spec.name),
        "team.name 须为 1 到 128 个字符，不可包含控制字符及首尾空白"
    );
    ensure!(
        (1..=8).contains(&spec.members.len()),
        "团队成员数须为 1 到 8 人"
    );
    let mut aliases = HashSet::new();
    for (i, m) in spec.members.iter().enumerate() {
        let n = i + 1;
        ensure!(
            m.role.chars().count() <= 64
                && m.role.chars().next().is_some_and(char::is_alphanumeric)
                && m.role
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_')),
            "第 {n} 位成员的 role 须为 1 到 64 个字符，以文字或数字开头，只能使用文字、数字、连字符或下划线"
        );
        ensure!(
            label(&m.title)
                && !m.title.starts_with(['@', '-', '＠', '－'])
                && !m.title.contains([':', '：']),
            "第 {n} 位成员的 title 无效，须为 1 到 128 个字符，不能模拟会话地址"
        );
        ensure!(
            matches!(m.harness, Host::Codex | Host::AgyCli),
            "第 {n} 位成员的宿主无效"
        );
        ensure!(
            !m.instructions.trim().is_empty()
                && m.instructions.len() <= MAX_INSTRUCTIONS_BYTES
                && !m
                    .instructions
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')),
            "第 {n} 位成员的 instructions 须为非空文本，不能超过 12 KiB 或含非法控制字符"
        );
        let role = alias_key(&m.role);
        let title = alias_key(&m.title);
        for alias in [&role, &title] {
            ensure!(
                !RESERVED.contains(&alias.as_str()),
                "第 {n} 位成员使用了保留名称 {alias}"
            );
        }
        ensure!(
            aliases.insert(role.clone()) && (title == role || aliases.insert(title)),
            "第 {n} 位成员的角色名或显示名与其他成员冲突"
        );
    }
    Ok(())
}

// Match the full role or title, using the same casing rule as validation. Even
// a malformed stored roster must never resolve an ambiguous alias by row order.
fn index<'a>(members: impl Iterator<Item = &'a Member>, name: &str) -> Option<usize> {
    let key = alias_key(name.strip_prefix('@').unwrap_or(name));
    let mut matches = members
        .enumerate()
        .filter(|(_, m)| alias_key(&m.role) == key || alias_key(&m.title) == key);
    let first = matches.next()?.0;
    matches.next().is_none().then_some(first)
}

pub fn binding_for_name(spec: &Spec, name: &str) -> Option<usize> {
    index(spec.members.iter(), name)
}

pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_team_bindings(
           address TEXT NOT NULL PRIMARY KEY REFERENCES peers(address),
           slot INTEGER NOT NULL CHECK(slot BETWEEN 0 AND 7),
           role TEXT NOT NULL,
           title TEXT NOT NULL,
           harness TEXT NOT NULL CHECK(harness IN ('codex','agy-cli')),
           instructions TEXT NOT NULL,
           verified_ms INTEGER NOT NULL CHECK(verified_ms > 0),
           active INTEGER NOT NULL CHECK(active IN (0,1))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS hiai_team_active_slot
            ON hiai_team_bindings(slot) WHERE active=1;",
    )?;
    Ok(())
}

fn installed(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_team_bindings')",[],|r|r.get(0))?)
}

fn list(conn: &Connection, peer: Option<Peer>, active_only: bool) -> Result<Vec<Binding>> {
    if !installed(conn)? {
        return Ok(Vec::new());
    }
    let mut query = conn.prepare(
        "SELECT address,role,title,harness,instructions,verified_ms,active FROM hiai_team_bindings
          WHERE (?1 IS NULL OR address=?1) AND (?2=0 OR active=1)
          ORDER BY active DESC,slot,verified_ms DESC,address",
    )?;
    let mut rows = query.query(params![peer.map(|p| p.to_string()), active_only])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let peer: Peer = row.get::<_, String>(0)?.parse()?;
        let harness = Host::parse(&row.get::<_, String>(3)?)?;
        ensure!(
            peer.host == harness && matches!(harness, Host::Codex | Host::AgyCli),
            "角色绑定的宿主与地址不符"
        );
        out.push(Binding {
            member: Member {
                role: row.get(1)?,
                title: row.get(2)?,
                harness,
                instructions: row.get(4)?,
                provision: Provision::Managed,
            },
            peer,
            verified_ms: row.get(5)?,
            active: row.get(6)?,
        });
    }
    Ok(out)
}

/// Active members in configuration order, followed by old sessions for address checks.
pub fn bindings(conn: &Connection) -> Result<Vec<Binding>> {
    list(conn, None, false)
}

pub fn by_peer(conn: &Connection, peer: Peer) -> Result<Option<Binding>> {
    Ok(list(conn, Some(peer), false)?.into_iter().next())
}

pub fn resolve(conn: &Connection, name: &str) -> Result<Peer> {
    let active = list(conn, None, true)?;
    let slot = index(active.iter().map(|b| &b.member), name)
        .context("没有唯一的已启用角色，请检查团队状态")?;
    Ok(active[slot].peer)
}

/// Install the entire checked roster at one commit. Any failure leaves the old
/// active set intact; obsolete addresses remain available only to by_peer/list.
#[cfg(test)]
fn publish(conn: &Connection, spec: &Spec, verified: &[(Peer, i64)]) -> Result<()> {
    publish_with(conn, None, spec, verified, |_| Ok(()))
}
pub fn publish_with(
    conn: &Connection,
    root: Option<&std::path::Path>,
    spec: &Spec,
    verified: &[(Peer, i64)],
    finish: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    validate(spec)?;
    ensure!(
        spec.members.len() == verified.len(),
        "验证结果与团队人数不一致"
    );
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let pins = crate::native_roles::pins(&tx)?;
    let mut addresses = HashSet::new();
    for (m, (p, stamp)) in spec.members.iter().zip(verified) {
        ensure!(
            *stamp > 0 && !p.id.is_nil(),
            "角色 {} 的验证结果无效",
            m.role
        );
        ensure!(
            addresses.insert(p.to_string()),
            "同一会话不能同时绑定多个角色"
        );
        if let Some(pin) = crate::native_roles::matching(&pins, m) {
            ensure!(*p == pin.peer && *stamp == pin.bound, "原会话绑定发生变化");
            if let Some(root) = root {
                crate::native_roles::validate_bound(root, &tx, m, *p)?;
            } else {
                crate::native_roles::validate_peer(&tx, m, *p)?;
            }
            continue;
        }
        ensure!(
            m.provision == Provision::Managed,
            "角色 {} 必须绑定原会话，不能以托管身份发布",
            m.role
        );
        ensure!(
            !pins.iter().any(|pin| pin.peer == *p),
            "原会话不能用作托管成员"
        );
        ensure!(p.host == m.harness, "角色 {} 的宿主与会话不符", m.role);
        let registered: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host=?)",
            params![p.to_string(), p.host.as_str()],
            |r| r.get(0),
        )?;
        ensure!(
            registered,
            "角色 {} 对应的会话未在本项目登记或宿主不匹配",
            m.role
        );
        if let Some(old) = by_peer(&tx, *p)? {
            ensure!(
                alias_key(&old.member.role) == alias_key(&m.role),
                "会话 {p} 已绑定角色 {}，请为 {} 使用新的会话",
                old.member.role,
                m.role
            );
        }
    }
    ensure_schema(&tx)?;
    for pin in &pins {
        if !spec
            .members
            .iter()
            .any(|m| m.role == pin.role && crate::native_roles::compatible(m, pin.peer))
        {
            tx.execute("DELETE FROM hiai_native_roles WHERE role=?", [&pin.role])?;
        }
    }
    tx.execute("UPDATE hiai_team_bindings SET active=0 WHERE active=1", [])?;
    for (i, (m, (p, stamp))) in spec.members.iter().zip(verified).enumerate() {
        if crate::native_roles::matching(&pins, m).is_some() {
            continue;
        }
        tx.execute(
            "INSERT INTO hiai_team_bindings(address,slot,role,title,harness,instructions,verified_ms,active)
             VALUES (?1,?2,?3,?4,?5,?6,?7,1)
             ON CONFLICT(address) DO UPDATE SET
               slot=excluded.slot,role=excluded.role,title=excluded.title,harness=excluded.harness,
               instructions=excluded.instructions,
               verified_ms=MAX(hiai_team_bindings.verified_ms,excluded.verified_ms),active=1",
            params![p.to_string(),i as i64,m.role,m.title,m.harness.as_str(),m.instructions,stamp]
        )?;
    }
    finish(&tx)?;
    tx.commit()?;
    Ok(())
}

pub fn deactivate(conn: &Connection) -> Result<usize> {
    if !installed(conn)? {
        return Ok(0);
    }
    Ok(conn.execute("UPDATE hiai_team_bindings SET active=0 WHERE active=1", [])?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const TEAM: &str = r#"version = 1
[team]
name = "HIAI 编审组"
[[members]]
role = "Editor"
title = "项目主编"
harness = "codex"
instructions = "按提纲撰写初稿。"
[[members]]
role = "审计员"
harness = "agy"
instructions = "独立审查，不改稿。"
"#;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE peers(address TEXT PRIMARY KEY,host TEXT NOT NULL);")
            .unwrap();
        conn
    }

    fn register(conn: &Connection, host: Host) -> Peer {
        let peer = Peer {
            host,
            id: Uuid::new_v4(),
        };
        conn.execute(
            "INSERT INTO peers(address,host) VALUES (?,?)",
            params![peer.to_string(), host.as_str()],
        )
        .unwrap();
        peer
    }

    #[test]
    fn strict_config_and_exact_aliases() {
        let spec = parse(TEAM).unwrap();
        assert_eq!(spec.name, "HIAI 编审组");
        assert_eq!(spec.members[1].harness, Host::AgyCli);
        assert_eq!(spec.members[1].title, "审计员");
        assert_eq!(
            spec,
            parse(&TEAM.replace("\"agy\"", "\"agy-cli\"")).unwrap()
        );
        assert_eq!(binding_for_name(&spec, "@EDITOR"), Some(0));
        assert_eq!(binding_for_name(&spec, "项目主编"), Some(0));
        assert_eq!(binding_for_name(&spec, "@审计员"), Some(1));
        for invalid in ["@@Editor", "Ed", "项目", "@ 审计员", "审计员 ", "codex", ""] {
            assert_eq!(binding_for_name(&spec, invalid), None);
        }
        for bad in [
            TEAM.replace("version = 1", "version = 2"),
            TEAM.replace("version = 1", ""),
            TEAM.replace("version = 1", "version = 1\nsurprise = true"),
            TEAM.replace("[team]", "[team]\nextra = 42"),
            TEAM.replace("HIAI 编审组", "  "),
            TEAM.replace("按提纲撰写初稿。", " "),
            TEAM.replace("role = \"审计员\"", "role = \"editor\""),
            TEAM.replace("项目主编", "审计员"),
            TEAM.replace("审计员", "reviewer\"\ntitle = \"edITOR"),
            TEAM.replace("审计员", "@bad"),
            TEAM.replace("项目主编", "agy:deadbeef"),
            TEAM.replace("项目主编", "操作员"),
            TEAM.replace("Editor", "OPERATOR"),
            TEAM.replace("Editor", "CoDeX"),
            TEAM.replace("Editor", "agy-cli"),
            TEAM.replace("harness = \"agy\"", "harness = \"operator\""),
            format!("{TEAM}\nunknown = true"),
            "version=1\nmembers=[]\n[team]\nname='empty'".to_owned(),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        let mut full = TEAM.to_string();
        for i in 0..6 {
            full.push_str(&format!(
                "\n[[members]]\nrole='角色{i}'\nharness='agy'\ninstructions='x'"
            ))
        }
        assert_eq!(parse(&full).unwrap().members.len(), 8);
        full.push_str("\n[[members]]\nrole='角色9'\nharness='agy'\ninstructions='x'");
        assert!(parse(&full).is_err());
    }

    #[test]
    fn unicode_names_and_byte_limits_are_distinct() {
        let mut spec = parse(TEAM).unwrap();
        spec.name = "一".repeat(128);
        spec.members[0].role = "主".repeat(64);
        spec.members[0].title = "审".repeat(128);
        spec.members[0].instructions = "字".repeat(4096);
        validate(&spec).unwrap();
        for change in 0..5 {
            let mut bad = spec.clone();
            match change {
                0 => bad.name.push('a'),
                1 => bad.members[0].role.push('a'),
                2 => bad.members[0].title.push('a'),
                3 => bad.members[0].instructions.push('a'),
                _ => bad.members[0].harness = Host::Operator,
            }
            assert!(validate(&bad).is_err());
        }
        for invalid in [
            "ＯＰＥＲＡＴＯＲ",
            "操\u{200b}作员",
            "ＡＧＹ－ＣＬＩ",
            "co\u{202e}dex",
            "＠admin",
        ] {
            assert!(parse(&TEAM.replace("项目主编", invalid)).is_err());
        }
        assert!(parse(&TEAM.replace("审计员", "ＥＤＩＴＯＲ")).is_err());
    }

    #[test]
    fn load_is_bounded_and_read_only() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("team.toml");
        assert!(load(d.path()).is_err());
        assert!(!path.exists());
        fs::write(&path, format!("\u{feff}{TEAM}")).unwrap();
        assert_eq!(load(d.path()).unwrap(), parse(TEAM).unwrap());
        fs::write(&path, " ".repeat(MAX_SPEC_BYTES + 1)).unwrap();
        assert!(load(d.path()).is_err());
    }

    #[test]
    fn reads_do_not_install_tables_or_change_database_version() {
        let conn = database();
        let peer = register(&conn, Host::Codex);
        conn.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(bindings(&conn).unwrap().is_empty());
        assert!(by_peer(&conn, peer).unwrap().is_none());
        assert!(resolve(&conn, "Editor").is_err());
        assert!(!installed(&conn).unwrap());
        conn.execute_batch("PRAGMA query_only=OFF").unwrap();
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 0);
    }

    #[test]
    fn publish_replace_deactivate_and_restore() {
        let conn = database();
        let team = parse(TEAM).unwrap();
        let writer = register(&conn, Host::Codex);
        let reviewer = register(&conn, Host::AgyCli);
        publish(&conn, &team, &[(writer, 10), (reviewer, 11)]).unwrap();
        publish(&conn, &team, &[(writer, 7), (reviewer, 12)]).unwrap();
        let active = bindings(&conn).unwrap();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].verified_ms, 10);
        assert_eq!(active[1].verified_ms, 12);
        assert_eq!(resolve(&conn, "@项目主编").unwrap(), writer);
        assert_eq!(resolve(&conn, "审计员").unwrap(), reviewer);
        assert!(resolve(&conn, "审计").is_err());
        assert_eq!(
            serde_json::to_value(&active[0]).unwrap()["peer"],
            writer.to_string()
        );
        let next = register(&conn, Host::Codex);
        let mut reduced = team.clone();
        reduced.members.pop();
        publish(&conn, &reduced, &[(next, 20)]).unwrap();
        assert_eq!(resolve(&conn, "@editor").unwrap(), next);
        assert!(resolve(&conn, "审计员").is_err());
        for old in [writer, reviewer] {
            assert!(!by_peer(&conn, old).unwrap().unwrap().active);
        }
        assert_eq!(deactivate(&conn).unwrap(), 1);
        assert_eq!(deactivate(&conn).unwrap(), 0);
        assert!(resolve(&conn, "Editor").is_err());
        publish(&conn, &team, &[(writer, 10), (reviewer, 12)]).unwrap();
        assert_eq!(resolve(&conn, "Editor").unwrap(), writer);
        assert!(!by_peer(&conn, next).unwrap().unwrap().active);
    }

    #[test]
    fn old_peers_can_reorder_but_never_change_their_roles() {
        let conn = database();
        let mut team = parse(TEAM).unwrap();
        let a = register(&conn, Host::Codex);
        let b = register(&conn, Host::AgyCli);
        publish(&conn, &team, &[(a, 10), (b, 11)]).unwrap();
        team.members.swap(0, 1);
        publish(&conn, &team, &[(b, 12), (a, 13)]).unwrap();
        let current = bindings(&conn).unwrap();
        assert_eq!(current[0].peer, b);
        assert_eq!(current[1].peer, a);
        team.members[1].role = "different".into();
        assert!(publish(&conn, &team, &[(b, 12), (a, 13)]).is_err());
        assert_eq!(bindings(&conn).unwrap(), current);
        deactivate(&conn).unwrap();
        assert!(publish(&conn, &team, &[(b, 12), (a, 13)]).is_err());
        assert!(resolve(&conn, "different").is_err());
    }

    #[test]
    fn invalid_inputs_and_mid_publish_failure_leave_roster_intact() {
        let conn = database();
        let team = parse(TEAM).unwrap();
        let a = register(&conn, Host::Codex);
        let b = register(&conn, Host::AgyCli);
        publish(&conn, &team, &[(a, 10), (b, 11)]).unwrap();
        let original = bindings(&conn).unwrap();
        let missing = Peer {
            host: Host::AgyCli,
            id: Uuid::new_v4(),
        };
        assert!(publish(&conn, &team, &[(a, 12), (missing, 13)]).is_err());
        assert!(publish(&conn, &team, &[(a, 12)]).is_err());
        assert!(publish(&conn, &team, &[(b, 12), (a, 13)]).is_err());
        assert!(publish(&conn, &team, &[(a, 0), (b, 13)]).is_err());
        let mut duplicate = team.clone();
        duplicate.members[1].harness = Host::Codex;
        assert!(publish(&conn, &duplicate, &[(a, 12), (a, 13)]).is_err());
        conn.execute_batch(
            "CREATE TEMP TRIGGER reject_last BEFORE INSERT ON hiai_team_bindings
            WHEN NEW.slot=1 BEGIN SELECT RAISE(ABORT,'simulate late failure'); END;",
        )
        .unwrap();
        assert!(publish(&conn, &team, &[(a, 90), (b, 91)]).is_err());
        assert_eq!(bindings(&conn).unwrap(), original);
    }
}
